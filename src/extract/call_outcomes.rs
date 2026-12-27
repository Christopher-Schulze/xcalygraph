//! Source evidence for a caller's handling of a failure. A return describes
//! the expression before deferred actions, not the final result.

use std::ops::Range;

use super::paired::Lexed;
use super::test_checks::Reader;
use crate::domain::filetype::FileType;

const RETURN_CALL: &str = "returns call";
const RETURN_SLOT: &str = "returns slot";
const IGNORES: &str = "ignores error";
const HANDLES: &str = "handles error";
const ENDS: &str = "exits on error";
const PANICS: &str = "panics on error";
const LOOSE: &str = "not awaited";

/// Reads the call of `name` on `line` inside of the function with the lines `body`; `signature`
/// is the one of the called function.
pub fn outcome(
    file_type: FileType,
    source: (&str, &Lexed),
    body: Range<u32>,
    line: u32,
    name: &str,
    signature: &str,
) -> Option<&'static str> {
    let way = way(file_type, signature, name)?;
    let reader = Reader::new(file_type, source, body)?;
    let mut sites = reader.sites(line, name);
    let site = sites.next()?;
    // Two calls on one line can end in two ways.
    if sites.next().is_some() {
        return None;
    }
    match way {
        Way::GoError => reader.go_error(site),
        Way::RustResult => reader.rust_result(site),
        Way::Promise => reader.promise(site),
    }
}

enum Way {
    GoError,
    RustResult,
    Promise,
}

/// How a function tells of its failure, by its signature.
fn way(file_type: FileType, signature: &str, name: &str) -> Option<Way> {
    let signature = signature.trim().trim_end_matches('{').trim_end();
    match file_type {
        FileType::Go => {
            crate::domain::go_text::returns_error(signature, name).then_some(Way::GoError)
        }
        FileType::Rust => {
            let given = signature.rsplit_once("->")?.1;
            let given = given.split(" where ").next().unwrap_or(given);
            let given = given.trim();
            let given = given
                .rsplit("::")
                .next()
                .filter(|_| !given.contains('<'))
                .unwrap_or(given);
            let head = given.split('<').next().unwrap_or(given);
            (head.rsplit("::").next() == Some("Result")).then_some(Way::RustResult)
        }
        FileType::JavaScript | FileType::TypeScript => {
            let given = signature
                .rsplit_once("):")
                .map_or("", |(_, given)| given.trim());
            let named = signature.split('(').next().unwrap_or("");
            (named.split_whitespace().any(|word| word == "async") || given.starts_with("Promise<"))
                .then_some(Way::Promise)
        }
        FileType::Python => signature.starts_with("async def ").then_some(Way::Promise),
        FileType::CSharp => {
            let given = signature.split('(').next().unwrap_or("");
            given
                .split_whitespace()
                .any(|word| matches!(word.split('<').next(), Some("Task" | "ValueTask")))
                .then_some(Way::Promise)
        }
        _ => None,
    }
}

impl Reader<'_> {
    fn is_before(&self, at: usize, steps: usize, words: &[&str]) -> bool {
        words.contains(&self.before(at, steps))
    }

    fn has(&self, range: Range<usize>, words: &[&str]) -> bool {
        range.into_iter().any(|at| self.is(at, words))
    }

    // Only the last bare operand of a simple return list. A conversion, a
    // selector or an intervening operation needs its own evidence.
    fn returns_slot(&self, at: usize, name: &str) -> bool {
        if self.at(at) != "return" || self.ends(at + 1) {
            return false;
        }
        let mut value = at + 1;
        while value < self.end() && self.at(value + 1) == "," {
            value += 2;
        }
        value < self.end() && self.at(value) == name && self.ends(value + 1)
    }

    fn go_error(&self, site: usize) -> Option<&'static str> {
        let (start, end) = (self.chain_start(site), self.chain_end(site));
        // Do not attribute a later method's result to the receiver call.
        if self.is_before(start, 1, &["defer", "go"])
            || self.at(site + 1) != "("
            || self.behind(site + 1) != end
            || self.before(end, 1) != ")"
            || !self.ends(end)
        {
            return None;
        }
        if self.at(start) == "return" {
            return (!self.ends(start + 1) && !self.is(start + 1, &["*", "&", "!"]))
                .then_some(RETURN_CALL);
        }
        if self.starts(start) {
            return Some(IGNORES);
        }
        let sign = start.checked_sub(1)?;
        if !self.is(sign, &["=", ":="]) {
            return None;
        }
        // The error is the last of `got, err := `; `:=` can be two tokens.
        let last = sign - usize::from(self.is_before(sign, 1, &[":"]));
        let name = self.before(last, 1);
        if name == "_" {
            return Some(IGNORES);
        }
        let binding = last.checked_sub(1)?;
        if !(self.starts(binding) || self.is_before(binding, 1, &[",", "if"])) {
            return None;
        }
        let next = end + usize::from(self.at(end) == ";");
        if self.returns_slot(next, name) {
            return Some(RETURN_SLOT);
        }
        let checked = (next..self.end()).find(|&at| self.at(at) == name)?;
        let compared =
            self.is(checked + 1, &["!=", "!"]) && self.has(checked + 1..checked + 4, &["nil"]);
        if !compared {
            return None;
        }
        let open = (checked..self.end()).find(|&at| self.is(at, &["{"]))?;
        let close = self.behind(open);
        // Only a short declaration in the initializer shadows an outer
        // name. An assignment there still reaches a subsequent return.
        let separate = self.at(next) == "if" && checked == next + 1;
        let initializer = self.at(end) == ";" && checked == next;
        let scoped = initializer && (self.at(sign) == ":=" || last != sign);
        let simple = self.before(open, 1) == "nil"
            && match self.at(checked + 1) {
                "!=" => open == checked + 3,
                "!" => open == checked + 4 && self.at(checked + 2) == "=",
                _ => false,
            };
        if simple && (separate || initializer) && self.returns_slot(open + 1, name) {
            return Some(RETURN_SLOT);
        }
        if self.has(
            open..close,
            &[
                "Fatal", "Fatalf", "Fatalln", "Exit", "panic", "Panic", "Panicf",
            ],
        ) {
            return Some(ENDS);
        }
        // Logging does not consume an error that the caller returns later.
        // Leave replacements, nonlocal jumps and disputed bindings open.
        if (separate || initializer && !scoped)
            && simple
            && self.returns_slot(close + usize::from(self.at(close) == ";"), name)
            && !self.has(
                open + 1..close,
                &["=", ":=", "{", "return", "goto", "continue", "break", "&"],
            )
        {
            return Some(RETURN_SLOT);
        }
        // A return in the guard's own block cuts off later uses. A return
        // inside a nested branch or function does not.
        let returns = self.has(open..close, &["return"]);
        let stops = returns
            && (open..close).any(|at| self.at(at) == "return" && self.around(at) == Some(open));
        let continues = !scoped && !stops;
        if continues && (close..self.end()).any(|at| self.at(at) == name) {
            return None;
        }
        // `return err`, `return fmt.Errorf("..: %w", err)`, `result = err`, `errs <- err`
        let leaves = (open..close).any(|at| {
            self.is(at, &["return"]) && {
                let behind = (at..close).take_while(|&it| it == at || !self.starts(it));
                behind.into_iter().any(|it| {
                    self.at(it) == name || self.at(it).to_ascii_lowercase().contains("err")
                })
            }
        });
        let kept = (open..close)
            .any(|at| self.at(at) == name && self.is_before(at, 1, &["=", "<-", "-", ":"]));
        // `errs.Add(file, err)`: a collector can give it back later; a log does not.
        let collected = (open..close).filter(|&at| self.at(at) == name).any(|at| {
            let call = self
                .around(at)
                .filter(|&call| call > open && self.is(call, &["("]));
            call.is_some_and(|call| {
                let receiver = self.before(call, 3).to_ascii_lowercase();
                self.is_before(call, 2, &["."])
                    && !["log", "fmt", "print", "slog", "err"]
                        .iter()
                        .any(|word| receiver == *word || receiver.ends_with("log"))
                    && !receiver.ends_with("logger")
            })
        });
        if collected {
            return None;
        }
        let other = returns
            && !(open..close).any(|at| {
                self.is(at, &["return"])
                    && (self.is(at + 1, &["}", ";", "nil", "false", "true"]) || self.starts(at + 1))
            });
        // `func load() (err error) { .. return }` gives the error back without its name.
        let bare =
            continues && (close..self.end()).any(|at| self.at(at) == "return" && self.ends(at + 1));
        let named = (returns || bare)
            && (0..site).any(|at| self.at(at) == name && self.at(at + 1) == "error");
        (!leaves && !kept && !other && !named).then_some(HANDLES)
    }

    fn rust_result(&self, site: usize) -> Option<&'static str> {
        let (start, end) = (self.chain_start(site), self.chain_end(site));
        let mut next = self.behind(site + 1);
        // `f::<T>()`, `return f()`
        if !self.is(site + 1, &["("]) || self.has(start..site, &["return", "yield"]) {
            return None;
        }
        if self.is(next, &["."]) && self.is(next + 1, &["await"]) {
            next += 2;
        }
        if self.is(next, &["?"]) {
            return None;
        }
        if self.is(next, &["."]) {
            return match self.at(next + 1) {
                "unwrap" | "expect" => Some(PANICS),
                "unwrap_or" | "unwrap_or_else" | "unwrap_or_default" | "is_ok" | "is_err" => {
                    Some(HANDLES)
                }
                "ok" if self.starts(start)
                    && self.is(end, &[";"])
                    && self.behind(next + 2) == end =>
                {
                    Some(IGNORES)
                }
                _ => None,
            };
        }
        if self.is(next, &[";"]) && self.starts(start) {
            return Some(IGNORES);
        }
        // `let _ = f();`
        if self.is_before(start, 1, &["="])
            && self.is_before(start, 2, &["_"])
            && self.is(next, &[";"])
        {
            return Some(IGNORES);
        }
        None
    }

    fn promise(&self, site: usize) -> Option<&'static str> {
        let (start, end) = (self.chain_start(site), self.chain_end(site));
        if self.has(start..site, &["await", "return", "yield"]) {
            return None;
        }
        let behind = self.behind(site + 1);
        if !self.is(site + 1, &["(", "<"]) {
            return None;
        }
        if self.has(behind..end, &["catch"]) {
            // `.catch((error) => reject(error))` passes it on.
            let passes = self.has(behind..end, &["reject", "throw", "return"]);
            return (!passes).then_some(HANDLES);
        }
        if self.has(
            behind..end,
            &[
                "then",
                "finally",
                "ContinueWith",
                "Wait",
                "Result",
                "GetAwaiter",
            ],
        ) {
            return None;
        }
        let first = start - usize::from(self.is_before(start, 1, &["void"]));
        let dropped = self.is_before(start, 1, &["="]) && self.is_before(start, 2, &["_"]);
        ((self.starts(first) || dropped) && self.ends(end)).then_some(LOOSE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_of_a_failure_is_read() {
        use FileType::{CSharp, Go, JavaScript, Python, Rust, TypeScript};
        let go = "func f() (int, error)";
        let rust = "fn f(a: u8) -> io::Result<u8>";
        let mut wrong: Vec<String> = Vec::new();
        for (file_type, signature, source, expected) in [
            (Go, go, "f()\ng()", IGNORES),
            (Go, go, "_ = f()", IGNORES),
            (Go, "func f(cb func() error)", "f(run)", ""),
            (Go, "func f() func() error", "f()", ""),
            (Go, "func f() (int, func() error)", "f()", ""),
            (Go, "func f() <-chan error", "f()", ""),
            (Go, "func f() (events chan error)", "f()", ""),
            (Go, "func f() (cb func() error, err error)", "f()", IGNORES),
            (Go, go, "x, _ := f()\nuse(x)", IGNORES),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn err\n}",
                RETURN_SLOT,
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn nil, fmt.Errorf(\"a: %w\", err)\n}",
                "",
            ),
            (
                Go,
                go,
                "if err := f(); err != nil {\n\tlog.Println(err)\n}",
                HANDLES,
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn nil, false\n}",
                HANDLES,
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn nil, errBad\n}",
                "",
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn ErrBad\n}",
                "",
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil {\n\treturn wrap(1)\n}",
                "",
            ),
            (
                Go,
                go,
                "if err := f(); err != nil {\n\tlog.Fatal(err)\n}",
                ENDS,
            ),
            (Go, go, "x, err := f()\nreturn x, err", RETURN_SLOT),
            (Go, go, "return f()", RETURN_CALL),
            (Go, go, "return c.store.f()", RETURN_CALL),
            (
                Go,
                go,
                "x, err := f()\nif err != nil { log.Print(err); return }\nif err := other(); err != nil { return }",
                HANDLES,
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil { if skip { return } }\nreturn x, err",
                "",
            ),
            (
                Go,
                go,
                "if err = f(); err != nil { log.Print(err) }\nreturn err",
                RETURN_SLOT,
            ),
            (
                Go,
                go,
                "func run() (err error) { err = f()\nif err != nil { log.Print(err) }\nreturn }",
                "",
            ),
            (Go, go, "return\nf()", ""),
            (Go, go, "return f().value()", ""),
            (Go, go, "return f(), nil", ""),
            (Go, go, "return wrap(f())", ""),
            (Go, go, "x, err := f()\nreturn x, other.err", ""),
            (
                Go,
                go,
                "x, err := f()\nif err != nil { log.Print(err) }\nreturn x, err",
                RETURN_SLOT,
            ),
            (
                Go,
                go,
                "if err := f(); err != nil { log.Print(err) }\nreturn err",
                HANDLES,
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil { err = nil }\nreturn x, err",
                "",
            ),
            (
                Go,
                go,
                "x, err := f()\nif err != nil { log.Print(err) }\nflush()\nreturn x, err",
                "",
            ),
            (Go, go, "defer f()", ""),
            (Go, go, "g(f())", ""),
            (Go, go, "if err := f(); err != nil {\n\tresult = err\n}", ""),
            (
                Go,
                go,
                "x, err := f(); func a() (err error) {\nif err != nil {\n\treturn\n}",
                "",
            ),
            (
                Go,
                go,
                "if err := f(); err != nil {\n\tmerr.Add(a, err)\n}",
                "",
            ),
            (
                Go,
                go,
                "if err := f(); err != nil {\n\tlog.Println(err)\n\tcontinue\n}",
                HANDLES,
            ),
            (Rust, rust, "return f(1);", ""),
            (
                JavaScript,
                "async function f()",
                "f().catch((e) => reject(e))",
                "",
            ),
            (Go, "func f() int", "f()", ""),
            (Rust, rust, "f(1)?;", ""),
            (Rust, rust, "let x = f(1)?;", ""),
            (Rust, rust, "f(1).unwrap();", PANICS),
            (Rust, rust, "let x = f(1).expect(\"a\");", PANICS),
            (Rust, rust, "let _ = f(1);", IGNORES),
            (Rust, rust, "f(1).ok();", IGNORES),
            (Rust, rust, "let x = f(1).ok();", ""),
            (Rust, rust, "let x = f(1).unwrap_or(2);", HANDLES),
            (Rust, rust, "f(1)", ""),
            (Rust, rust, "let x = f(1);", ""),
            (Rust, rust, "f(1).map_err(E::new)?;", ""),
            (Rust, "fn f(a: u8) -> Option<u8>", "f(1).unwrap();", ""),
            (JavaScript, "async function f()", "f()\ng()", LOOSE),
            (JavaScript, "async function f()", "await f()", ""),
            (JavaScript, "async function f()", "void f()", LOOSE),
            (JavaScript, "async function f()", "f().catch(log)", HANDLES),
            (JavaScript, "async function f()", "f().then(g)", ""),
            (JavaScript, "async function f()", "const p = f()", ""),
            (JavaScript, "async function f()", "g(() => f())", ""),
            (JavaScript, "async function f()", "return f()", ""),
            (JavaScript, "function f()", "f()", ""),
            (
                TypeScript,
                "f(a: number): Promise<void>",
                "this.f(1);",
                LOOSE,
            ),
            (Python, "async def f(a)", "f(1)", LOOSE),
            (Python, "async def f(a)", "await f(1)", ""),
            (Python, "async def f(a)", "asyncio.create_task(f(1))", ""),
            (CSharp, "public async Task f()", "f();", LOOSE),
            (CSharp, "public Task<int> f()", "_ = f();", LOOSE),
            (CSharp, "public Task<int> f()", "var x = f().Result;", ""),
        ] {
            let lines = source.lines().count() as u32;
            let found = outcome(
                file_type,
                (source, &Lexed::default()),
                1..lines + 1,
                1,
                "f",
                signature,
            )
            .unwrap_or("");
            if found != expected {
                wrong.push(format!("{found:?} for {expected:?}: {source}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }
}
