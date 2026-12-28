//! Constants that the expressions of a Julia file read, from its tokens: both extraction paths
//! call this pass, so neither has to know the roles of names.

use super::julia_tokens::{self, Kind, Token};
use crate::domain::facts::{Facts, SymKind};
use crate::domain::hash::FastSet;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::Spans;

pub(in crate::extract) fn add(source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let lines: Vec<usize> = std::iter::once(0)
        .chain(memchr::memchr_iter(b'\n', source).map(|end| end + 1))
        .collect();
    let mut reader = Reader::new(spans, facts);
    let Ok(tokens) = julia_tokens::tokens(text) else {
        return;
    };
    let mut pass = Pass {
        text,
        closing: Vec::new(),
        tokens: tokens.list,
        lines: &lines,
        facts,
    };
    pass.join_lines();
    pass.read(&mut reader);
    let found = reader.finish(false);
    found.apply(facts);
}

/// What the names directly inside a bracket are.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    /// Parameters of a function, targets of `(a, b) = ..`, `(a, b) -> ..`, `for (a, b) in ..`.
    Names,
    /// `where {T, N}`, `struct Row{T}`.
    TypeNames,
    /// Arguments: `limit = 1` names a parameter.
    Arguments,
    Values,
}

/// A statement whose names are no reads.
#[derive(Clone, Copy, PartialEq)]
enum Statement {
    Plain,
    /// `using`, `import`, `export`, `public`.
    Lists,
    Global,
    /// `local a, b`, `do a, b`: names up to `=`.
    Local,
    For,
}

struct Pass<'s, 'f> {
    text: &'s str,
    tokens: Vec<Token>,
    /// The token that closes the bracket opened by this one, else 0.
    closing: Vec<usize>,
    /// The first byte of every line of the file.
    lines: &'f [usize],
    facts: &'f Facts,
}

impl<'s> Pass<'s, '_> {
    fn at(&self, index: usize) -> &'s str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    fn before(&self, index: usize) -> &'s str {
        index.checked_sub(1).map_or("\n", |before| self.at(before))
    }

    /// Drops line ends inside brackets and pairs the brackets.
    fn join_lines(&mut self) {
        let mut depth = 0usize;
        self.tokens.retain(|token| {
            match token.kind {
                Kind::Open => depth += 1,
                Kind::Close => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 || token.kind != Kind::Line
        });
        self.closing = vec![0; self.tokens.len()];
        let mut open = Vec::new();
        for index in 0..self.tokens.len() {
            match self.tokens[index].kind {
                Kind::Open => open.push(index),
                Kind::Close => {
                    if let Some(start) = open.pop() {
                        self.closing[start] = index;
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether `=` follows the bracket closed at `index`, behind `::Row` and `where {T}`.
    fn defines(&self, index: usize) -> bool {
        let mut next = index + 1;
        while matches!(self.at(next), "::" | "where") {
            next += 2;
            while self.at(next) == "." {
                next += 2;
            }
            if self.at(next) == "{" {
                next = self.closing[next].max(next) + 1;
            }
        }
        self.at(next) == "="
    }

    /// `limit, rest = ..`: the names of a statement in front of `=`.
    fn is_target(&self, index: usize) -> bool {
        let mut last = index + 1;
        while self.at(last) == "," {
            last += 2;
        }
        let mut first = index;
        while self.before(first) == "," && first >= 2 {
            first -= 2;
        }
        julia_tokens::is_assignment(self.at(last))
            && matches!(self.before(first), "\n" | ";" | "let" | "begin")
    }

    fn inside(&self, open: usize, header: bool, statement: Statement) -> Inside {
        let before = self.before(open);
        match self.at(open) {
            "{" if before == "where" => Inside::TypeNames,
            "{" if open >= 2 && matches!(self.at(open - 2), "struct" | "type") => Inside::TypeNames,
            "(" => {
                let close = self.closing[open];
                let next = self.at(close + 1);
                let names = (header && next != "(")
                    || next == "->"
                    || self.defines(close)
                    || (statement == Statement::For && matches!(before, "for" | ","))
                    || (statement == Statement::Local && matches!(before, "do" | ","));
                let called = open
                    .checked_sub(1)
                    .map(|name| self.tokens[name])
                    // `"$(limit)"` calls nothing.
                    .is_some_and(|name| {
                        name.end == self.tokens[open].start && name.kind != Kind::Insert
                    });
                match (names, called) {
                    (true, _) => Inside::Names,
                    (_, true) => Inside::Arguments,
                    _ => Inside::Values,
                }
            }
            _ => Inside::Values,
        }
    }

    fn read(&self, reader: &mut Reader<'s>) {
        let mut brackets: Vec<Inside> = Vec::new();
        let mut statement = Statement::Plain;
        let mut header = false;
        let mut globals: FastSet<(Option<u32>, &str)> = FastSet::default();
        for (index, token) in self.tokens.iter().enumerate() {
            let word = self.at(index);
            match token.kind {
                // The first line end inside `export a,` does not end the list.
                Kind::Line => {
                    if statement != Statement::Lists || !matches!(self.before(index), "," | ":") {
                        statement = Statement::Plain;
                    }
                }
                Kind::Open => {
                    let inside = self.inside(index, header, statement);
                    header &= inside != Inside::Names;
                    brackets.push(inside);
                }
                Kind::Close => {
                    brackets.pop();
                }
                Kind::Sign => match word {
                    ";" if brackets.is_empty() => statement = Statement::Plain,
                    "=" if statement == Statement::Local => statement = Statement::Plain,
                    _ => {}
                },
                Kind::Name | Kind::Word => {
                    match word {
                        "function" | "macro" => header = true,
                        "using" | "import" | "export" | "public" if self.before(index) == "\n" => {
                            statement = Statement::Lists;
                        }
                        "global" => statement = Statement::Global,
                        "local" | "do" | "catch" => statement = Statement::Local,
                        "for" => statement = Statement::For,
                        _ => {}
                    }
                    // `ENV["HOME"]` is a fact of its own.
                    if word == "ENV" || !reader.matters(word) || self.is_symbol(index) {
                        continue;
                    }
                    let start = token.start as usize;
                    let scope = reader.scope(start);
                    let kind = scope
                        .and_then(|scope| self.facts.symbols.get(scope as usize))
                        .map(|symbol| symbol.kind());
                    let mut role = self.role(index, brackets.last().copied(), statement, kind);
                    if statement == Statement::Global {
                        globals.insert((scope, word));
                    } else if role == Role::Declared && globals.contains(&(scope, word)) {
                        role = Role::Read;
                    }
                    let line = self.lines.partition_point(|&line| line <= start) as u32;
                    reader.note(role, token.start, word, line);
                }
                _ => {}
            }
        }
    }

    /// `:limit`, but not the end of `1:limit`.
    fn is_symbol(&self, index: usize) -> bool {
        let Some(colon) = index.checked_sub(1).filter(|&at| self.at(at) == ":") else {
            return false;
        };
        let range = colon.checked_sub(1).is_some_and(|value| {
            let value = self.tokens[value];
            value.end == self.tokens[colon].start
                && matches!(
                    value.kind,
                    Kind::Name
                        | Kind::Word
                        | Kind::Number
                        | Kind::Char
                        | Kind::Close
                        | Kind::End
                        | Kind::Prime
                )
        });
        self.tokens[colon].end == self.tokens[index].start && !range
    }

    fn role(
        &self,
        index: usize,
        inside: Option<Inside>,
        statement: Statement,
        scope: Option<SymKind>,
    ) -> Role {
        let (before, after) = (self.before(index), self.at(index + 1));
        let called = after == "(" && self.tokens[index].end == self.tokens[index + 1].start;
        // Outside functions an assignment sets the variable of the file.
        let in_function = scope.is_some_and(|kind| kind.is_callable() || kind == SymKind::Macro);
        let local = if in_function {
            Role::Declared
        } else {
            Role::Other
        };
        if matches!(before, "." | "@") || called || statement == Statement::Lists {
            return Role::Other;
        }
        if before == "where" || after == "->" {
            return Role::Declared;
        }
        match inside {
            Some(Inside::Names) if matches!(before, "(" | "," | ";") => return Role::Declared,
            Some(Inside::TypeNames) if matches!(before, "{" | ",") => return Role::Declared,
            Some(Inside::Arguments | Inside::Values)
                if after == "=" && matches!(before, "(" | "," | ";") =>
            {
                return Role::Label;
            }
            _ => {}
        }
        match statement {
            Statement::For
                if matches!(before, "for" | ",") && matches!(after, "in" | "=" | "∈") =>
            {
                return Role::Declared;
            }
            Statement::Local
                if inside.is_none() && matches!(before, "local" | "do" | "catch" | ",") =>
            {
                return Role::Declared;
            }
            _ => {}
        }
        let starts = matches!(before, "\n" | ";");
        if scope == Some(SymKind::Struct) && starts {
            return Role::Other;
        }
        if inside.is_none() && (self.is_target(index) || starts && after == "::") {
            return local;
        }
        Role::Read
    }
}
