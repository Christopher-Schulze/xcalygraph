//! Variables that a shell script sets outside its functions, and who reads or changes them. The
//! pass works on the tokens and serves both extraction paths.

use super::bash::{Bk, Bt, assignment_name, scan, shell_variable};
use crate::domain::facts::{Facts, SymKind, Symbol};
use crate::domain::hash::FastSet;
use crate::extract::constant_reads::{Scopes, is_constant_name, line_symbol, value};
use crate::extract::engine::Spans;

pub(in crate::extract) fn add(source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let lexer = scan(source);
    if lexer.bad {
        return;
    }
    let scopes = Scopes::new(spans);
    let mut words = Words {
        text,
        tokens: &lexer.toks,
        scopes: &scopes,
        defined: Vec::new(),
        set: Vec::new(),
        locals: FastSet::default(),
    };
    words.read();
    let Words {
        defined,
        set,
        locals,
        ..
    } = words;
    let mut own: FastSet<&str> = FastSet::default();
    for (kind, token, name) in defined {
        if own.insert(name) {
            let start = token.start as usize;
            facts.symbols.push(Symbol {
                exported: true,
                ..line_symbol(text, kind, name, start, token.line, '#')
            });
        }
    }
    let assigned: FastSet<&str> = set.iter().map(|&(_, _, name)| name).collect();
    let mut uses: Vec<(u32, u32, &str)> = lexer
        .toks
        .iter()
        .filter(|token| token.kind == Bk::Var)
        .map(|token| (token.name_start, token.name_end, token.line))
        .chain(lexer.names.iter().copied())
        .map(|(start, end, line)| (start, line, &text[start as usize..end as usize]))
        .chain(set.iter().copied())
        .collect();
    uses.sort_unstable();
    let sources = !facts.imports.is_empty();
    let mut seen: FastSet<(Option<u32>, &str)> = FastSet::default();
    for (start, line, name) in uses {
        // A name that nothing here sets may come from a sourced script.
        let wanted =
            own.contains(name) || (sources && is_constant_name(name) && !assigned.contains(name));
        if !wanted || scopes.hides(&locals, start as usize, name, false) {
            continue;
        }
        let scope = scopes.at(start as usize);
        if (scope.is_some() || !own.contains(name)) && seen.insert((scope, name)) {
            facts.refs.push(value(name, None, scope, line, start));
        }
    }
}

struct Words<'s, 'f> {
    text: &'s str,
    tokens: &'s [Bt],
    scopes: &'f Scopes<'f>,
    defined: Vec<(SymKind, Bt, &'s str)>,
    /// Assignments: start, line, name.
    set: Vec<(u32, u32, &'s str)>,
    /// `local limit`, per function.
    locals: FastSet<(Option<u32>, &'s str)>,
}

impl<'s> Words<'s, '_> {
    fn at(&self, index: usize) -> &'s str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    /// The token behind the word that starts at `index`, with its strings and substitutions.
    fn word_end(&self, index: usize) -> usize {
        let mut next = index + 1;
        let (mut depth, mut quoted, mut ticks) = (0usize, false, false);
        while let Some(token) = self.tokens.get(next) {
            let open = depth > 0 || quoted || ticks;
            if !open && token.start != self.tokens[next - 1].end {
                break;
            }
            match token.kind {
                Bk::Punct(b'(') => depth += 1,
                Bk::Punct(b')') if depth > 0 => depth -= 1,
                Bk::Punct(b'"') if depth == 0 => quoted = !quoted,
                Bk::Punct(b'`') if depth == 0 => ticks = !ticks,
                Bk::Punct(_) | Bk::Newline | Bk::Comment if !open => break,
                _ => {}
            }
            next += 1;
        }
        next
    }

    fn ends_command(&self, index: usize) -> bool {
        self.tokens.get(index).is_none_or(|token| {
            matches!(token.kind, Bk::Newline | Bk::Comment)
                || matches!(token.kind, Bk::Punct(byte) if b";&|)}`".contains(&byte))
        })
    }

    fn read(&mut self) {
        let mut depth = 0usize;
        let mut starts = true;
        for (index, token) in self.tokens.iter().enumerate() {
            match token.kind {
                Bk::Punct(b'(') => depth += 1,
                Bk::Punct(b')') => depth = depth.saturating_sub(1),
                _ => {}
            }
            // `name_end`: a word of code, no text in quotes.
            if starts && token.kind == Bk::Word && token.name_end == 1 {
                self.command(index, depth);
            }
            starts = matches!(token.kind, Bk::Newline)
                || matches!(token.kind, Bk::Punct(byte) if b";&|(){}`".contains(&byte))
                || token.kind == Bk::Word
                    && matches!(
                        self.at(index),
                        "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "!"
                    );
        }
    }

    /// Notes what the command at `index` sets.
    fn command(&mut self, index: usize, depth: usize) {
        let token = self.tokens[index];
        let scope = self.scopes.at(token.start as usize);
        let at_line_start = token.start == 0
            || self.text[..token.start as usize].ends_with('\n')
                && !self.text[..token.start as usize].ends_with("\\\n");
        let in_file = scope.is_none() && at_line_start && depth == 0;
        let command = self.at(index);
        let declares = matches!(
            command,
            "readonly" | "declare" | "typeset" | "export" | "local"
        );
        let mut found: Vec<(Bt, &'s str, bool)> = Vec::new();
        let mut flags = "";
        let mut next = if declares { index + 1 } else { index };
        while !self.ends_command(next) {
            let word = self.at(next);
            let part = self.tokens[next];
            if declares && word.starts_with('-') {
                flags = word;
            } else if let Some(name) = assignment_name(word) {
                found.push((part, name, true));
            } else if declares && shell_variable(word) {
                found.push((part, word, false));
            } else if !declares {
                // `LANG=C sort` sets it for one command.
                return;
            }
            next = self.word_end(next);
        }
        let own = matches!(command, "local" | "declare" | "typeset") && !flags.contains('g');
        for (part, name, sets) in found {
            if own && scope.is_some() {
                self.locals.insert((scope, name));
            } else if sets {
                self.set.push((part.start, part.line, name));
                if in_file {
                    let kind = if command == "readonly" || flags.contains('r') {
                        SymKind::Const
                    } else {
                        SymKind::Var
                    };
                    self.defined.push((kind, part, name));
                }
            }
        }
    }
}
