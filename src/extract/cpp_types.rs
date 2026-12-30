//! The written types of C++ values: `std::unique_ptr<Store> store_`, `auto it = stores.find(id)`,
//! `for (auto& [id, store] : stores)`. The queries keep the plain name of a type only, which says
//! nothing about what a pointer or container holds. Read from the tokens, once for both
//! extraction paths; `src/resolve/cpp_values.rs` follows them.

use super::fast::lexer::{Tok, Token};
use super::function_pointers::code_tokens;
use crate::domain::facts::{
    CPP_ARROW, CPP_INITIALIZER, CPP_NAMED, CPP_PLAIN, CPP_USED_NAME, CPP_USED_SPACE, Facts,
    NO_ARITY, Ref, RefKind, SourceIdentity, SourceIdentityKind,
};

const UNPAIRED: usize = usize::MAX;
/// A longer type or value is not kept.
const LONGEST: usize = 240;

struct Reader<'s> {
    source: &'s str,
    tokens: Vec<Token>,
    pairs: Vec<usize>,
    /// The bracket each token stands in.
    outer: Vec<usize>,
    fields: Vec<String>,
    locals: Vec<String>,
    /// Name tokens of calls behind a path of several names: `db::Env::Default()`.
    calls: Vec<(usize, usize)>,
    /// Name tokens of the bases and members that a constructor initializes.
    initialized: Vec<usize>,
    /// The lines on which a type of a namespace is written: `net::Row`.
    named: std::collections::BTreeMap<String, Vec<u32>>,
}

pub fn add(source: &[u8], facts: &mut Facts) {
    let Ok(source) = std::str::from_utf8(source) else {
        return;
    };
    let mut reader = Reader {
        source,
        tokens: code_tokens(source, false),
        pairs: Vec::new(),
        outer: Vec::new(),
        fields: Vec::new(),
        locals: Vec::new(),
        calls: Vec::new(),
        initialized: Vec::new(),
        named: std::collections::BTreeMap::new(),
    };
    if !reader.pair() {
        reader.tokens = code_tokens(source, true);
        if !reader.pair() {
            return;
        }
    }
    reader.read();
    reader.indexed();
    reader.arrows();
    reader.report_calls(facts);
    let arguments = reader.arguments(facts);
    for (path, lines) in &reader.named {
        let lines: Vec<String> = lines.iter().map(u32::to_string).collect();
        let line = format!("{CPP_NAMED}\t{path}\t{}", lines.join(","));
        reader.fields.push(line);
    }
    let mut all = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, mut lines) in [
        (SourceIdentityKind::CppFields, reader.fields),
        (SourceIdentityKind::CppLocals, reader.locals),
        (SourceIdentityKind::CallArguments, arguments),
    ] {
        if kind == SourceIdentityKind::CppFields {
            lines.sort();
            lines.dedup();
        }
        if !lines.is_empty() {
            all.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    all.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = (!all.is_empty()).then(|| all.into_boxed_slice());
}

impl<'s> Reader<'s> {
    fn text(&self, at: usize) -> &'s str {
        self.tokens
            .get(at)
            .and_then(|token| self.source.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn is_word(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    fn pair(&mut self) -> bool {
        self.pairs = vec![UNPAIRED; self.tokens.len()];
        self.outer = vec![UNPAIRED; self.tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for at in 0..self.tokens.len() {
            if self.tokens[at].bad {
                return false;
            }
            let closes = match self.text(at) {
                ")" => "(",
                "]" => "[",
                "}" => "{",
                _ => "",
            };
            if !closes.is_empty() {
                match open.pop() {
                    Some(opener) if self.text(opener) == closes => {
                        self.pairs[opener] = at;
                        self.pairs[at] = opener;
                    }
                    _ => return false,
                }
            }
            self.outer[at] = open.last().copied().unwrap_or(UNPAIRED);
            if matches!(self.text(at), "(" | "[" | "{") {
                open.push(at);
            }
        }
        open.is_empty()
    }

    fn read(&mut self) {
        for at in 0..self.tokens.len() {
            if self.is_word(at) && self.text(at + 1) == ":" && self.text(at + 2) == ":" {
                self.name(at);
            }
            match self.text(at) {
                "<" => self.templated(at),
                "auto" if self.is_word(at) => self.deduced(at),
                "template" => self.class_template(at),
                "(" => {
                    self.path_call(at);
                    self.constructed(at);
                }
                "*" | "&" => self.pointer_member(at),
                ":" => self.initializers(at),
                "using" if self.is_word(at) => self.using(at),
                _ => {}
            }
        }
    }

    /// Variables of a plain type that code reads with `[..]`: `Row rows` has the operator of its
    /// class, `Row* rows` and `Row rows[3]` give a row. Marked, as other calls on them need nothing.
    fn indexed(&mut self) {
        let mut names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for at in 0..self.tokens.len() {
            if self.is_word(at)
                && self.text(at + 1) == "["
                && self.pairs[at + 1] != UNPAIRED
                && matches!(self.text(self.pairs[at + 1] + 1), "." | "-" | "[")
            {
                names.insert(self.text(at));
            }
            // `(*row).open()`, `*row;`, `for (auto& row : rows)` over an array
            let taken = self.is_word(at)
                && at > 1
                && (self.text(at - 1) == "*"
                    && matches!(self.text(at - 2), "(" | "=" | "return" | ",")
                    || self.text(at - 1) == ":" && self.text(at - 2) != ":")
                && matches!(self.text(at + 1), ")" | ";");
            if taken {
                names.insert(self.text(at));
            }
        }
        if names.is_empty() {
            return;
        }
        for at in 2..self.tokens.len() {
            if !self.is_word(at)
                || !names.contains(self.text(at))
                || !matches!(
                    self.text(at + 1),
                    "," | ")" | ";" | "=" | "(" | "{" | "[" | ":"
                )
            {
                continue;
            }
            let mut last = at - 1;
            while last > 0 && matches!(self.text(last), "*" | "&") {
                last -= 1;
            }
            let signs = last + 1..at;
            let mut first = last;
            while first > 2 && self.text(first - 1) == ":" && self.is_word(first - 3) {
                first -= 3;
            }
            let class = self
                .text(last)
                .starts_with(|ch: char| ch.is_ascii_uppercase());
            let opens = first == 0
                || matches!(
                    self.text(first - 1),
                    "(" | "," | ";" | "{" | "}" | ")" | "const"
                );
            let in_class = self.outer[at] != UNPAIRED
                && self.text(self.outer[at]) == "{"
                && self.class_of(self.outer[at]).is_some();
            if !self.is_word(last) || !class || !opens || in_class {
                continue;
            }
            let pointers = signs.filter(|&sign| self.text(sign) == "*").count()
                + usize::from(self.text(at + 1) == "[");
            let written = format!(
                "{CPP_PLAIN}{}{}",
                self.span(first, last),
                "*".repeat(pointers)
            );
            self.declare(at, &written);
        }
    }

    /// `row->open()` where the last declaration of the name is `Row row` and no `Row* row`: the
    /// class has an operator for it. So has the `Row` behind `(*rows)->open()`.
    fn arrows(&mut self) {
        let mut plain: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
        let mut found = Vec::new();
        for at in 1..self.tokens.len() {
            let arrow = self.text(at + 1) == "-"
                && self.text(at + 2) == ">"
                && self.is_word(at + 3)
                && self.text(at + 4) == "(";
            if arrow {
                let first = self.pairs[at];
                let taken = self.text(at) == ")"
                    && first + 3 == at
                    && self.text(first + 1) == "*"
                    && self.is_word(first + 2);
                if taken || self.is_word(at) && plain.get(self.text(at)) == Some(&true) {
                    found.push(self.tokens[at + 3].start);
                }
                continue;
            }
            if !self.is_word(at) || !matches!(self.text(at + 1), "," | ")" | ";" | "=" | "{" | "(")
            {
                continue;
            }
            let mut last = at - 1;
            while last > 0 && self.text(last) == "&" {
                last -= 1;
            }
            let word = self.text(last);
            if self.is_word(last) && word.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                plain.insert(self.text(at), true);
            } else if matches!(word, "*" | ">" | "auto") {
                plain.insert(self.text(at), false);
            }
        }
        let line = |byte: &u32| format!("{CPP_ARROW}\t{byte}\t{byte}\t");
        self.locals.extend(found.iter().map(line));
    }

    /// `[](auto& a, auto& b)` in `std::sort(rows.begin(), rows.end(), ..)` takes the items.
    fn lambda_parameter(&mut self, auto: usize, name: usize) {
        const OF_BOTH: [&str; 9] = [
            "sort",
            "stable_sort",
            "max_element",
            "min_element",
            "is_sorted",
            "unique",
            "nth_element",
            "partial_sort",
            "adjacent_find",
        ];
        const OF_ONE: [&str; 18] = [
            "for_each",
            "find_if",
            "find_if_not",
            "count_if",
            "any_of",
            "all_of",
            "none_of",
            "remove_if",
            "erase_if",
            "copy_if",
            "partition",
            "stable_partition",
            "transform",
            "generate",
            "replace_if",
            "partition_point",
            "partition_copy",
            "remove_copy_if",
        ];
        let list = self.outer[auto];
        if list == UNPAIRED || self.text(list) != "(" || !self.before_is(list, "]") {
            return;
        }
        let call = self.outer[self.pairs[list - 1]];
        if call == UNPAIRED || self.text(call) != "(" || call < 4 || !self.is_word(call - 1) {
            return;
        }
        let place = (list + 1..auto).filter(|&at| self.text(at) == ",").count();
        let function = self.text(call - 1);
        let fits =
            OF_BOTH.contains(&function) && place < 2 || OF_ONE.contains(&function) && place == 0;
        let ranges = self.text(call - 4) == "ranges";
        let standard = self.before_is(call - 1, ":") && (ranges || self.text(call - 4) == "std");
        if !fits || !standard {
            return;
        }
        let first = call + 1;
        let mut end = first;
        while !matches!(self.text(end), "" | "," | ")") {
            end = if self.pairs[end] != UNPAIRED {
                self.pairs[end]
            } else {
                end
            } + 1;
        }
        if end == first {
            return;
        }
        let value = self.span(first, end - 1);
        // The whole container, or the place that an iterator stands at.
        let written = if ranges || function == "erase_if" {
            format!("*{value}")
        } else {
            format!("=*{value}")
        };
        self.declare(name, &written);
    }

    /// The end of the path of names that starts at `at`: `net::Row`.
    fn path_end(&self, at: usize) -> usize {
        let mut last = at;
        while self.text(last + 1) == ":" && self.text(last + 2) == ":" && self.is_word(last + 3) {
            last += 3;
        }
        last
    }

    /// `net::Row` as a type; a call names its namespace itself.
    fn name(&mut self, at: usize) {
        if at > 0 && self.text(at - 1) == ":" && at > 2 && self.is_word(at - 3) {
            return;
        }
        let last = self.path_end(at);
        let called = self.text(last + 1) == "("
            && self
                .text(last)
                .starts_with(|ch: char| ch.is_ascii_lowercase());
        if last == at || self.text(at) == "std" || called {
            return;
        }
        let path = self.span(at, last);
        let line = self.tokens[last].line;
        if path.len() <= LONGEST {
            let lines = self.named.entry(path).or_default();
            if lines.last() != Some(&line) {
                lines.push(line);
            }
        }
    }

    /// `using namespace net;` and `using net::Row;`, up to the end of the block around it.
    fn using(&mut self, at: usize) {
        let whole = self.text(at + 1) == "namespace";
        let first = at + 1 + usize::from(whole);
        let last = self.path_end(first);
        if !self.is_word(first) || self.text(last + 1) != ";" || !whole && last == first {
            return;
        }
        let path = self.span(first, last);
        let end = match self.outer[at] {
            UNPAIRED => u32::MAX,
            open => self.tokens[self.pairs[open]].line,
        };
        if path.len() <= LONGEST && self.text(first) != "std" {
            let kind = if whole { CPP_USED_SPACE } else { CPP_USED_NAME };
            let line = self.tokens[at].line;
            self.fields.push(format!("{kind}\t{path}\t{line},{end}"));
        }
    }

    /// `std::unique_ptr<Store> store_;`, a parameter or a loop variable of a templated type.
    fn templated(&mut self, open: usize) {
        let Some(name) = open.checked_sub(1).filter(|&at| self.is_word(at)) else {
            return;
        };
        let mut first = name;
        while first >= 3
            && self.text(first - 1) == ":"
            && self.text(first - 2) == ":"
            && self.is_word(first - 3)
        {
            first -= 3;
        }
        let before = first.checked_sub(1).map_or("", |at| self.text(at));
        if matches!(
            before,
            "." | ">" | "<" | "return" | "new" | "class" | "struct" | "case"
        ) || self.text(name) == "template"
        {
            return;
        }
        let Some(close) = self.angle_close(open) else {
            return;
        };
        let mut at = close + 1;
        // `std::map<int, Store>::iterator`
        while self.text(at) == ":" && self.text(at + 1) == ":" && self.is_word(at + 2) {
            at += 3;
        }
        let end = at;
        while matches!(self.text(at), "*" | "&" | "const") {
            at += 1;
        }
        if !self.is_word(at) || matches!(self.text(at), "operator" | "final" | "override") {
            return;
        }
        let mut written = self.span(first, end - 1);
        if (end..at).any(|at| self.text(at) == "*") {
            written.push('*');
        }
        match self.text(at + 1) {
            ";" | "=" | "{" | "," | ")" | "[" => self.declare(at, &written),
            ":" if self.text(at + 2) != ":" => self.declare(at, &written),
            // `std::vector<Store> all(10);` in a function, not `std::vector<Store> all();`.
            "(" if self.in_function(at)
                && self.pairs[at + 1] > at + 2
                && matches!(self.text(self.pairs[at + 1] + 1), ";" | ",") =>
            {
                self.declare(at, &written);
            }
            _ => {}
        }
        // `std::vector<Store> left, right;`
        let mut next = at + 1;
        while self.text(next) == ","
            && self.is_word(next + 1)
            && matches!(self.text(next + 2), "," | ";" | "=")
            && self.outer[at] != UNPAIRED
            && self.text(self.outer[at]) == "{"
        {
            self.declare(next + 1, &written);
            next += 2;
        }
    }

    /// `template <class T, class U> class Box`: the names its members are written with.
    fn class_template(&mut self, at: usize) {
        let Some(close) = (self.text(at + 1) == "<")
            .then(|| self.angle_close(at + 1))
            .flatten()
        else {
            return;
        };
        let class = matches!(self.text(close + 1), "class" | "struct");
        let name = if class {
            close + 2
        } else {
            // `template <class T> T* Store::make(T row)`
            let limit = (close + 48).min(self.tokens.len());
            let open = (close + 1..limit)
                .find(|&at| matches!(self.text(at), "(" | ";" | "{" | "=" | "using" | "template"));
            match open {
                Some(open) if self.text(open) == "(" => open - 1,
                _ => return,
            }
        };
        if !self.is_word(name) {
            return;
        }
        let mut names = Vec::new();
        let mut last = "";
        let mut depth = 0_usize;
        let mut open = true;
        for at in at + 2..=close {
            match self.text(at) {
                "," if depth == 0 => {
                    names.push(last);
                    open = true;
                }
                "=" if depth == 0 => open = false,
                "<" => depth += 1,
                ">" => depth = depth.saturating_sub(1),
                word if open && depth == 0 && self.is_word(at) => last = word,
                _ => {}
            }
        }
        names.push(last);
        let name = self.text(name);
        let kind = if class { "<" } else { "<()" };
        self.fields
            .push(format!("{name}\t{kind}\t{}", names.join(",")));
    }

    /// `Repairer repairer(name, options);`, which the queries take for a function.
    fn constructed(&mut self, open: usize) {
        let Some(name) = open.checked_sub(1).filter(|&at| self.is_word(at)) else {
            return;
        };
        let Some(mut first) = name.checked_sub(1).filter(|&at| self.is_word(at)) else {
            return;
        };
        let last = first;
        while first >= 3
            && self.before_is(first, ":")
            && self.text(first - 2) == ":"
            && self.is_word(first - 3)
        {
            first -= 3;
        }
        let starts = first == 0 || matches!(self.text(first - 1), ";" | "{" | "}");
        let ends = self.text(self.pairs[open] + 1) == ";" && self.pairs[open] > open + 1;
        let word = self.text(last);
        if starts
            && ends
            && !matches!(
                word,
                "return" | "else" | "delete" | "new" | "throw" | "auto" | "goto"
            )
            && self.in_function(open)
        {
            let written = self.span(first, last);
            self.declare(name, &written);
        }
    }

    /// A call behind two or more `::`, which the queries read for one only.
    fn path_call(&mut self, open: usize) {
        let mut name = open;
        if self.before_is(open, ">") {
            // `app::util::make<Store>(..)`
            let mut depth = 0_usize;
            loop {
                let Some(before) = name.checked_sub(1) else {
                    return;
                };
                name = before;
                match self.text(name) {
                    ">" => depth += 1,
                    "<" => depth -= 1,
                    ";" | "{" | "}" => return,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
            }
        }
        let Some(name) = name.checked_sub(1).filter(|&at| self.is_word(at)) else {
            return;
        };
        let mut first = name;
        let mut names = 1;
        while first >= 3
            && self.before_is(first, ":")
            && self.text(first - 2) == ":"
            && self.is_word(first - 3)
        {
            first -= 3;
            names += 1;
        }
        if names > 2 && self.in_function(open) {
            self.calls.push((first, name));
        }
    }

    /// `const Comparator* policy_;` in a class: the queries drop the star.
    fn pointer_member(&mut self, star: usize) {
        let mut name = star + 1;
        while matches!(self.text(name), "*" | "&" | "const") {
            name += 1;
        }
        let open = self.outer[star];
        let member = open != UNPAIRED
            && self.text(open) == "{"
            && self.is_word(name)
            && matches!(self.text(name + 1), ";" | "=" | "{" | "[")
            && star.checked_sub(1).is_some_and(|at| self.is_word(at));
        if member && self.class_of(open).is_some() {
            let mut first = star - 1;
            while first >= 3
                && self.before_is(first, ":")
                && self.text(first - 2) == ":"
                && self.is_word(first - 3)
            {
                first -= 3;
            }
            let written = format!("{}{}", self.span(first, star - 1), self.text(star));
            self.declare(name, &written);
        }
    }

    /// `Writer(Mutex* mu) : Base(1), cv(mu) {`: each constructs a base or a member.
    fn initializers(&mut self, colon: usize) {
        if !self.before_is(colon, ")") || !self.is_word(colon + 1) {
            return;
        }
        let mut at = colon + 1;
        let mut found = Vec::new();
        loop {
            let mut name = at;
            while self.text(name + 1) == ":" && self.text(name + 2) == ":" && self.is_word(name + 3)
            {
                name += 3;
            }
            let mut open = name + 1;
            if self.text(open) == "<" {
                match self.angle_close(open) {
                    Some(close) => open = close + 1,
                    None => return,
                }
            }
            if !self.is_word(name) || !matches!(self.text(open), "(" | "{") {
                return;
            }
            // `options_(Sanitize(options))`: the result takes the place, nothing is constructed.
            let close = self.pairs[open];
            let mut value = open + 1;
            while self.is_word(value) && self.text(value + 1) == ":" && self.text(value + 2) == ":"
            {
                value += 3;
            }
            let is_result = self.is_word(value)
                && self.text(value + 1) == "("
                && self.pairs[value + 1] + 1 == close;
            if !is_result {
                found.push(name);
            }
            let next = close + 1;
            match self.text(next) {
                "," => at = next + 1,
                "{" => break,
                _ => return,
            }
        }
        self.initialized.extend(found);
    }

    fn before_is(&self, at: usize, text: &str) -> bool {
        at.checked_sub(1).is_some_and(|at| self.text(at) == text)
    }

    /// Lines `byte<TAB>argument<TAB>argument` of the calls on an object, for overloads. A literal
    /// or a sum tells no class, so a call with nothing else is left out.
    fn arguments(&self, facts: &Facts) -> Vec<String> {
        /// More arguments than that tell nothing new about the overload.
        const MOST: usize = 6;
        let mut lines = Vec::new();
        for reference in &facts.refs {
            if reference.kind != RefKind::Call
                || !(1..=MOST).contains(&usize::from(reference.arity))
                || reference.qualifier.is_none()
            {
                continue;
            }
            let name = self
                .tokens
                .binary_search_by_key(&reference.byte, |token| token.start);
            let Ok(open) = name.map(|name| name + 1) else {
                continue;
            };
            if self.text(open) != "(" {
                continue;
            }
            let close = self.pairs[open];
            let (mut from, mut at) = (open + 1, open + 1);
            let mut line = reference.byte.to_string();
            let mut telling = false;
            while at <= close {
                match self.text(at) {
                    "(" | "[" | "{" => at = self.pairs[at],
                    "," | ")" if at > from => {
                        let plain = self.is_word(from) || matches!(self.text(from), "*" | "&");
                        let written = if plain {
                            self.span(from, at - 1)
                        } else {
                            String::new()
                        };
                        telling |= !written.is_empty();
                        line.push('\t');
                        line.push_str(&written);
                        from = at + 1;
                    }
                    _ => {}
                }
                at += 1;
            }
            if telling {
                lines.push(line);
            }
        }
        lines
    }

    fn report_calls(&self, facts: &mut Facts) {
        let paths = self.calls.iter();
        let paths = paths.map(|&(first, name)| (name, self.span(first, name - 3)));
        let constructed = self.initialized.iter();
        let constructed = constructed.map(|&name| (name, CPP_INITIALIZER.to_owned()));
        for (name, qualifier) in paths.chain(constructed) {
            let token = self.tokens[name];
            let known = |it: &Ref| it.byte == token.start && it.kind == RefKind::Call;
            if facts.refs.iter().any(known) {
                continue;
            }
            let scope = facts
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, it)| it.line <= token.line && token.line <= it.end_line)
                .min_by_key(|(_, it)| it.end_line - it.line)
                .and_then(|(index, _)| u32::try_from(index).ok());
            facts.refs.push(Ref {
                kind: RefKind::Call,
                name: self.text(name).into(),
                qualifier: Some(qualifier.as_str().into()),
                scope,
                line: token.line,
                byte: token.start,
                arity: NO_ARITY,
            });
        }
    }

    fn angle_close(&self, open: usize) -> Option<usize> {
        let mut depth = 0_usize;
        let mut at = open;
        loop {
            match self.text(at) {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                "(" | "[" => at = self.pairs[at],
                "" | ";" | "{" | "}" | ")" | "]" | "|" => return None,
                "&" if self.text(at + 1) == "&" && self.is_word(at + 2) => return None,
                _ => {}
            }
            at += 1;
        }
    }

    /// `auto store = make();`, `auto& [id, store] : stores` and `if (auto it = ..; ..)`.
    fn deduced(&mut self, auto: usize) {
        let mut at = auto + 1;
        while matches!(self.text(at), "*" | "&" | "const") {
            at += 1;
        }
        let mut names = Vec::new();
        if self.text(at) == "[" {
            let close = self.pairs[at];
            let parts = (at + 1..close).filter(|&at| self.is_word(at));
            names.extend(
                parts
                    .enumerate()
                    .map(|(position, at)| (at, format!("[{position}]"))),
            );
            at = close;
        } else if self.is_word(at) {
            names.push((at, String::new()));
        }
        if let [(name, _)] = names.as_slice()
            && matches!(self.text(at + 1), "," | ")")
        {
            return self.lambda_parameter(auto, *name);
        }
        let kind = match self.text(at + 1) {
            "=" if self.text(at + 2) != "=" => "=",
            ":" if self.text(at + 2) != ":" => "*",
            _ => return,
        };
        let first = at + 2;
        let mut end = first;
        while !matches!(self.text(end), "" | ";" | "," | ")" | "}") {
            end = if self.pairs[end] != UNPAIRED {
                self.pairs[end]
            } else {
                end
            } + 1;
        }
        if end == first {
            return;
        }
        let value = self.span(first, end - 1);
        for (name, part) in names {
            // The pattern stands in the block or header that `auto` stands in.
            self.outer[name] = self.outer[auto];
            self.declare(name, &format!("{kind}{part}{value}"));
        }
    }

    /// Source of the tokens without comments and line breaks.
    fn span(&self, first: usize, last: usize) -> String {
        let mut text = String::new();
        for at in first..=last {
            let word = |text: &str| text.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_');
            if word(&text) && self.tokens[at].kind != Tok::Punct {
                text.push(' ');
            }
            text.push_str(self.text(at));
        }
        text
    }

    /// Whether the innermost brace around a token opens the body of a function or lambda.
    fn in_function(&self, at: usize) -> bool {
        let mut open = self.outer[at];
        while open != UNPAIRED {
            if self.text(open) == "{" {
                return self.class_of(open).is_none() && !self.is_namespace(open);
            }
            open = self.outer[open];
        }
        false
    }

    fn is_namespace(&self, brace: usize) -> bool {
        let head = brace.saturating_sub(8)..brace;
        let last = head.rev().find(|&at| {
            matches!(
                self.text(at),
                "namespace" | "extern" | ";" | "}" | ")" | "{"
            )
        });
        last.is_some_and(|at| matches!(self.text(at), "namespace" | "extern"))
    }

    /// Name of the class whose body the brace opens.
    fn class_of(&self, brace: usize) -> Option<&'s str> {
        let mut at = brace;
        // Back to the keyword over the bases: `class Disk final : public Store<int> {`.
        for _ in 0..64 {
            at = at.checked_sub(1)?;
            match self.text(at) {
                "class" | "struct" | "union" => {
                    let mut name = at + 1;
                    while self.text(name) == "[" || self.text(name) == "alignas" {
                        name = if self.text(name) == "[" {
                            self.pairs[name] + 1
                        } else {
                            self.pairs[name + 1] + 1
                        };
                    }
                    // `struct DBImpl::Writer {`
                    while self.text(name + 1) == ":" && self.text(name + 2) == ":" {
                        name += 3;
                    }
                    // `class STORAGE_EXPORT Store {`
                    if self.is_word(name + 1) && !matches!(self.text(name + 1), "final") {
                        name += 1;
                    }
                    return self.is_word(name).then(|| self.text(name));
                }
                ";" | "{" | "}" | "=" | ")" | "enum" => return None,
                _ => {}
            }
        }
        None
    }

    fn declare(&mut self, name: usize, written: &str) {
        if written.len() > LONGEST || written.contains('\t') {
            return;
        }
        let token = self.tokens[name];
        let mut open = self.outer[name];
        if open != UNPAIRED
            && self.text(open) == "{"
            && let Some(owner) = self.class_of(open)
        {
            let field = self.text(name);
            self.fields.push(format!("{owner}\t{field}\t{written}"));
            return;
        }
        // Visible up to the end of the block, of the body behind a header or parameter list.
        let mut end = self.source.len();
        if open != UNPAIRED && self.text(open) == "(" {
            let mut at = self.pairs[open] + 1;
            loop {
                match self.text(at) {
                    "" | ";" => break,
                    // `: items_{1} {`: the brace of a member initializer follows its name.
                    "{" if !(self.is_word(at - 1)
                        && !matches!(
                            self.text(at - 1),
                            "const" | "noexcept" | "override" | "final" | "mutable" | "else"
                        )
                        && matches!(self.text(at - 2), ":" | ",")) =>
                    {
                        break;
                    }
                    _ if self.pairs[at] != UNPAIRED && self.pairs[at] > at => at = self.pairs[at],
                    "}" | ")" | "]" | "," => break,
                    _ => {}
                }
                at += 1;
            }
            match self.text(at) {
                "{" => end = self.tokens[self.pairs[at]].end as usize,
                "" => {}
                _ => end = self.tokens[at].end as usize,
            }
            open = UNPAIRED;
        }
        if open != UNPAIRED {
            end = self.tokens[self.pairs[open]].end as usize;
        }
        self.locals.push(format!(
            "{}\t{}\t{end}\t{written}",
            self.text(name),
            token.start
        ));
    }
}
