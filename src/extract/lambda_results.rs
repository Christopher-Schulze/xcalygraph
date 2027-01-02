//! What the lambdas and method references of Java and C# give: `row -> row.page()` in
//! `rows.map(row -> row.page())`. Noted by the call that takes them and their place among its
//! arguments, for `crate::resolve::flow`, which follows the value with the parameter in it.

use super::fast::lexer::Lexer;
use super::paired::Paired;
use crate::domain::facts::{self, Facts, SourceIdentity, SourceIdentityKind};
use crate::domain::filetype::FileType;

/// Tokens between a lambda and the bracket that it stands in, and of one value.
const LONGEST: usize = 256;

/// Adds a line `call<TAB>=>place<TAB>byte:line:value` for each of them to the written locals.
pub(super) fn add(language: FileType, text: &str, facts: &mut Facts) {
    let bytes = text.as_bytes();
    let code = match language {
        #[cfg(feature = "lang-java")]
        FileType::Java => Paired::new(text, Lexer::new_java(bytes)),
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Paired::new(text, Lexer::new_cs(bytes)),
        _ => Paired::new(text, Lexer::new(bytes)),
    };
    let reader = Reader { code, language };
    let mut lines = String::new();
    for at in 1..reader.code.count() {
        // `var rows = new List<Row>()`: the name keeps the head of the type alone.
        if reader.code.at(at) == "=" && reader.code.at(at + 1) == "new" {
            let named = at > 1 && reader.code.at(at - 2) == "var" && reader.code.is_word(at - 1);
            if let Some((value, end)) = named.then(|| reader.value(at + 1)).flatten()
                && let Some(written) = value.strip_prefix('=').filter(|it| it.contains('<'))
                && reader.code.at(end) == ";"
            {
                // The binding of a new object stands at the start of its statement.
                lines.push_str(&format!(
                    "{}\t{}\t{written}\n",
                    reader.code.start(at - 2),
                    reader.code.at(at - 1),
                ));
            }
            continue;
        }
        let arrow = match reader.code.at(at) {
            ">" => {
                let sign = if language == FileType::Java { "-" } else { "=" };
                reader.code.at(at - 1) == sign && reader.touches(at - 1)
            }
            // `Row::page`
            ":" => language == FileType::Java && reader.names_method(at),
            _ => false,
        };
        if !arrow {
            continue;
        }
        let first = at - 1;
        let Some((callee, place)) = reader.taker(first) else {
            continue;
        };
        // The lambda in `options => options.Read = row => 1` is no argument itself.
        if reader.code.at(at) == ">" && !reader.is_argument(first) {
            continue;
        }
        if language == FileType::CSharp
            && let Some(gives) = reader.gives(first, at + 1)
        {
            lines.push_str(&format!(
                "{}\t{}{place}\t{}\n",
                reader.code.start(callee),
                facts::LAMBDA_GIVES,
                u8::from(gives),
            ));
        }
        let value = if reader.code.at(at) == ":" {
            reader.reference(at)
        } else {
            reader.body(at + 1)
        };
        if let Some((start, value)) = value {
            lines.push_str(&format!(
                "{}\t{}{place}\t{}:{}:{value}\n",
                reader.code.start(callee),
                facts::LAMBDA_RESULT,
                reader.code.start(start),
                reader.code.line(start),
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    let known = identities
        .iter_mut()
        .find(|it| it.kind == SourceIdentityKind::WrittenLocals);
    match known {
        Some(known) => known.identity.push_str(&lines),
        None => identities.push(SourceIdentity {
            kind: SourceIdentityKind::WrittenLocals,
            index: 0,
            identity: lines,
        }),
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

struct Reader<'t> {
    code: Paired<'t>,
    language: FileType,
}

impl Reader<'_> {
    /// Whether a sign ends where the next one starts.
    fn touches(&self, at: usize) -> bool {
        self.code
            .tokens
            .get(at)
            .zip(self.code.tokens.get(at + 1))
            .is_some_and(|(one, next)| one.end == next.start)
    }

    /// `::` between a name and the end of an argument.
    fn names_method(&self, at: usize) -> bool {
        self.code.at(at - 1) == ":"
            && self.code.is_word(at + 1)
            && matches!(self.code.at(at + 2), "," | ")")
            && at > 1
            && self.code.is_word(at - 2)
    }

    /// The name of the call whose argument stands around a token, and the place of the argument.
    fn taker(&self, from: usize) -> Option<(usize, usize)> {
        let (mut at, mut place) = (from, 0);
        for _ in 0..LONGEST {
            at = at.checked_sub(1)?;
            match self.code.byte(at) {
                b')' | b']' | b'}' => {
                    let open = self.code.partner[at] as usize;
                    at = (open < at).then_some(open)?;
                }
                b',' => place += 1,
                b'(' => {
                    let mut name = at.checked_sub(1)?;
                    // `rows.Select<Row, Page>(row => row.Page)`
                    if self.code.at(name) == ">" {
                        let least = name.saturating_sub(LONGEST);
                        name = (least..name)
                            .rev()
                            .find(|&open| self.code.at(open) == "<")?
                            .checked_sub(1)?;
                    }
                    let called = self.code.is_word(name)
                        && !matches!(
                            self.code.at(name),
                            "if" | "while" | "switch" | "return" | "for" | "foreach" | "using"
                        );
                    return called.then_some((name, place));
                }
                b'{' | b'[' | b';' => return None,
                _ => {}
            }
        }
        None
    }

    /// Whether the lambda with its arrow at a place is a whole argument, after a name or a cast.
    fn is_argument(&self, arrow: usize) -> bool {
        let Some(last) = arrow.checked_sub(1) else {
            return false;
        };
        let first = match self.code.at(last) {
            ")" => self.code.partner[last] as usize,
            _ => last,
        };
        let before = |at: usize| at.checked_sub(1).map_or("", |at| self.code.at(at));
        let first = first - usize::from(matches!(before(first), "async" | "static"));
        matches!(before(first), "(" | "," | ":" | ")")
    }

    /// Whether the lambda of C# with its body at `at` gives a value; nothing where the body can be
    /// either: `() => row.Go()`, `() => throw error`.
    fn gives(&self, arrow: usize, at: usize) -> Option<bool> {
        let code = &self.code;
        let front = arrow.checked_sub(1)?;
        let first = match code.at(front) {
            ")" => code.partner[front] as usize,
            _ => front,
        };
        if first > 0 && code.at(first - 1) == "async" {
            return None;
        }
        if code.at(at) == "{" {
            let end = code.behind(at);
            let mut inner = at + 1;
            let mut thrown = false;
            while inner < end {
                match code.at(inner) {
                    "return" => return Some(code.at(inner + 1) != ";"),
                    "throw" => thrown = true,
                    // The body of another lambda or local function.
                    "{" if code.at(inner - 1) == ">" || code.at(inner - 1) == ")" => {
                        let control = code.at(inner - 1) == ")" && {
                            let open = code.partner[inner - 1] as usize;
                            open > 0
                                && matches!(
                                    code.at(open - 1),
                                    "if" | "for"
                                        | "foreach"
                                        | "while"
                                        | "switch"
                                        | "using"
                                        | "lock"
                                        | "catch"
                                        | "fixed"
                                )
                        };
                        if !control {
                            inner = code.behind(inner);
                            continue;
                        }
                    }
                    _ => {}
                }
                inner += 1;
            }
            return (!thrown).then_some(false);
        }
        let mut end = at;
        while end < code.count() && !matches!(code.at(end), "," | ")" | ";" | "}") {
            // `row.Count = 1`, `count++` and calls stand as statements too.
            let sign = code.at(end);
            let assigns = sign == "="
                && code.at(end + 1) != "="
                && code.at(end + 1) != ">"
                && !matches!(code.at(end - 1), "=" | "!" | "<" | ">");
            if assigns || matches!(sign, "throw" | "await" | "new") || end > at + LONGEST {
                return None;
            }
            end = if code.opens(end) {
                code.behind(end)
            } else {
                end + 1
            };
        }
        let last = code.at(end.checked_sub(1)?);
        let steps = matches!(last, "+" | "-");
        let calls = last == ")" && !self.has_operator(at, end);
        (end > at && !steps && !calls).then_some(true)
    }

    /// Whether an operator joins two values between two places: `a.B() + 1`, `a && b`.
    fn has_operator(&self, at: usize, end: usize) -> bool {
        let code = &self.code;
        let mut at = at;
        while at < end {
            if matches!(
                code.at(at),
                "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "=" | "is" | "as"
            ) {
                return true;
            }
            at = if code.opens(at) {
                code.behind(at)
            } else {
                at + 1
            };
        }
        false
    }

    /// The value behind the arrow in front of `at`: an expression or `{ return row; }`.
    fn body(&self, at: usize) -> Option<(usize, String)> {
        let mut start = at;
        let block = self.code.at(at) == "{";
        if block {
            start += 1;
            if self.code.at(start) != "return" {
                return None;
            }
            start += 1;
        }
        let found = self
            .value(start)
            .filter(|&(_, end)| matches!(self.code.at(end), "," | ")" | ";"));
        let (value, end) = found.or_else(|| self.expression(start))?;
        let ends = if block {
            self.code.at(end) == ";" && self.code.at(end + 1) == "}"
        } else {
            matches!(self.code.at(end), "," | ")")
        };
        ends.then_some((start, value))
    }

    /// The text of a value that is no path: `(row, page: row.Page)`, `open ? row : other`.
    fn expression(&self, start: usize) -> Option<(String, usize)> {
        const LONGEST: usize = 200;
        let code = &self.code;
        let mut at = start;
        while at < code.count()
            && at < start + LONGEST
            && !matches!(code.at(at), "," | ")" | ";" | "}")
        {
            at = if code.opens(at) {
                code.behind(at)
            } else {
                at + 1
            };
        }
        let text = code.text.get(code.start(start)..code.start(at))?.trim_end();
        if text.len() > LONGEST {
            return None;
        }
        let read = code.at(start) == "(" || text.contains(" ? ") || text.contains("??");
        (read && !text.contains(['"', '\'', '{', '\t'])).then(|| (facts::normalize_space(text), at))
    }

    /// `Row::page` behind the `::` that ends at `at`.
    fn reference(&self, at: usize) -> Option<(usize, String)> {
        // `Map.Entry::getValue`
        let mut class = at - 2;
        while class > 2 && self.code.at(class - 1) == "." && self.code.is_word(class - 2) {
            class -= 2;
        }
        let alone = class > 0 && matches!(self.code.at(class - 1), "(" | ",");
        alone.then(|| {
            let (class_name, method) = (self.code.at(at - 2), self.code.at(at + 1));
            (class, format!("{class_name}::{method}"))
        })
    }

    /// A path of names and calls, `=Row` for `new Row(1)`, and the index behind it.
    fn value(&self, start: usize) -> Option<(String, usize)> {
        let code = &self.code;
        let awaits = self.language == FileType::CSharp && code.at(start) == "await";
        let mut at = start + usize::from(awaits);
        if code.at(at) == "new" {
            let first = at + 1;
            at = first;
            while code.is_word(at) || code.at(at) == "." {
                at += 1;
            }
            let mut last = at.checked_sub(1).filter(|&last| last >= first)?;
            if code.at(at) == "<" {
                last = (at..code.count().min(at + LONGEST)).find(|&end| {
                    code.byte(end) == b'>' && matches!(code.byte(end + 1), b'(' | b'{')
                })?;
                at = last + 1;
            }
            if !matches!(code.at(at), "(" | "{") {
                return None;
            }
            at = code.behind(at);
            if code.at(at) == "{" {
                at = code.behind(at);
            }
            let written = code
                .text
                .get(code.start(first)..code.tokens[last].end as usize)?;
            // `new Row(1).page()` goes on.
            let whole = !matches!(code.at(at), "." | "[");
            return whole.then(|| (format!("={}", facts::normalize_space(written)), at));
        }
        let mut path = String::new();
        for _ in 0..LONGEST {
            if !code.is_word(at)
                || !code
                    .at(at)
                    .starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
            {
                return None;
            }
            path.push_str(code.at(at));
            at += 1;
            if code.at(at) == "(" {
                path.push_str("()");
                at = code.behind(at);
            }
            while code.at(at) == "[" {
                path.push_str("[]");
                at = code.behind(at);
            }
            if code.at(at) == "!" {
                at += 1;
            }
            if code.at(at) == "?" && code.at(at + 1) == "." {
                at += 1;
            }
            if code.at(at) != "." {
                if awaits {
                    path.push('.');
                    path.push_str(facts::STEP_AWAIT);
                }
                let plain = matches!(path.as_str(), "null" | "true" | "false" | "default");
                return (!plain).then_some((path, at));
            }
            path.push('.');
            at += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(language: FileType, text: &str) -> String {
        let mut facts = Facts::default();
        add(language, text, &mut facts);
        facts
            .source_identities
            .map(|all| all[0].identity.clone())
            .unwrap_or_default()
    }

    #[test]
    fn lambdas_of_csharp_tell_whether_they_give_a_value() {
        for (body, expected) in [
            ("1", Some(true)),
            ("b.C", Some(true)),
            ("b.C() + 1", Some(true)),
            ("b == 1", Some(true)),
            ("{ return b; }", Some(true)),
            ("{ if (b) { return 1; } throw d; }", Some(true)),
            ("{ }", Some(false)),
            ("{ b.C(); }", Some(false)),
            ("{ if (b) return; b.C(); }", Some(false)),
            ("{ e.F(g => { return g; }); }", Some(false)),
            // They stand as a statement and as a value.
            ("b.C()", None),
            ("b.C = 1", None),
            ("b++", None),
            ("new B()", None),
            ("throw b", None),
            ("{ throw b; }", None),
        ] {
            let read = read(FileType::CSharp, &format!("a.F(b => {body});"));
            let first = read.lines().find(|line| line.starts_with("2\t=>!"));
            let gives = first.map(|line| line.ends_with('1'));
            assert_eq!(gives, expected, "{body}: {read}");
        }
        assert!(!read(FileType::CSharp, "a.F(async b => { });").contains("=>!"));
        assert!(!read(FileType::Java, "a.f(b -> 1);").contains("=>!"));
    }

    #[test]
    fn values_of_lambdas_stand_by_their_call() {
        for (language, text, expected) in [
            (FileType::Java, "a.map(b -> b.c());", "2\t=>0\t11:1:b.c()\n"),
            (FileType::Java, "a.f(1, B::c);", "2\t=>1\t7:1:B::c\n"),
            (
                FileType::Java,
                "f(b -> { return new C<D>(b); });",
                "0\t=>0\t16:1:=C<D>\n",
            ),
            (
                FileType::CSharp,
                "a.F<B>(b => b?.C!.D[0]);",
                "2\t=>!0\t1\n2\t=>0\t12:1:b.C.D[]\n",
            ),
            (
                FileType::CSharp,
                "f(async b => await b.C());",
                "0\t=>0\t13:1:b.C().#await\n",
            ),
            // Neither a path nor one value.
            (FileType::Java, "a.map(b -> b + 1);", ""),
            (FileType::Java, "a.map(b -> { b.c(); return b; });", ""),
            (
                FileType::Java,
                "a.map(b -> b ? c : d);",
                "2\t=>0\t11:1:b ? c : d\n",
            ),
            (
                FileType::CSharp,
                "a.f(b => (b, c: b.d));",
                "2\t=>0\t9:1:(b, c: b.d)\n",
            ),
            (FileType::Java, "a.f(B.C::d);", "2\t=>0\t4:1:C::d\n"),
            (FileType::CSharp, "if (a >= b) f();", ""),
            (FileType::CSharp, "a switch { b => c };", ""),
        ] {
            assert_eq!(read(language, text), expected, "{text}");
        }
    }

    #[test]
    fn repeated_text_is_read_once() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        let started = std::time::Instant::now();
        for text in [
            "f(a -> ",
            "f(a => ",
            "a.b(c -> c.",
            "(",
            ")",
            "{",
            "[",
            "f(a, ",
            "A::b, ",
            "f<",
            "var a = new B<",
            "-> { return a; ",
            "a.b().",
            "a[",
            "f(a -> (b, ",
            "f(a -> b ? c : ",
        ] {
            for language in [FileType::Java, FileType::CSharp] {
                read(language, &text.repeat(20_000));
            }
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
        proof.keep();
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A { void f() { var a = new B<C>(1) { D = 2 }; g(h, x => x.y()!.z[0], async () => await k(), L::m); } }";
        for end in 0..code.len() {
            for language in [FileType::Java, FileType::CSharp] {
                read(language, &code[..end]);
                read(language, &code[end..]);
            }
        }
    }
}
