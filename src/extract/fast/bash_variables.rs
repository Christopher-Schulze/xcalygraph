//! Variables that a shell script sets outside its functions, and who reads or changes them. The
//! pass reads the script itself and serves both extraction paths.

use super::bash::{Lines, read_script};
use crate::domain::facts::{Facts, SymKind, Symbol};
use crate::domain::hash::FastSet;
use crate::extract::constant_reads::{Scopes, is_constant_name, line_symbol, value};
use crate::extract::engine::Spans;

pub(in crate::extract) fn add(path: &str, source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let Ok(shell) = read_script(path, text) else {
        return;
    };
    let log = &shell.log;
    let lines = Lines::new(text);
    let scopes = Scopes::new(spans);
    // What `read NAME` or `(( NAME = 1 ))` sets does not come from the environment.
    let written: FastSet<&str> = log.written.iter().copied().collect();
    facts
        .envs
        .retain(|env| !written.contains(env.name.as_str()));
    let mut own: FastSet<&str> = FastSet::default();
    // Assignments: start, name.
    let mut set: Vec<(u32, &str)> = Vec::new();
    // `local limit`, per function.
    let mut locals: FastSet<(Option<u32>, &str)> = FastSet::default();
    for setting in &log.settings {
        let command = setting.command as usize;
        let scope = scopes.at(command);
        let local = matches!(setting.declares, "local" | "declare" | "typeset")
            && !setting.flags.contains('g');
        if local && scope.is_some() {
            locals.insert((scope, setting.name));
            continue;
        }
        if !setting.has_value {
            continue;
        }
        set.push((setting.start, setting.name));
        let front = &text[..command];
        let starts_line = front.is_empty() || front.ends_with('\n') && !front.ends_with("\\\n");
        if scope.is_none() && starts_line && !setting.nested && own.insert(setting.name) {
            let kind = if setting.declares == "readonly" || setting.flags.contains('r') {
                SymKind::Const
            } else {
                SymKind::Var
            };
            let start = setting.start as usize;
            facts.symbols.push(Symbol {
                exported: true,
                ..line_symbol(text, kind, setting.name, start, lines.of(start), '#')
            });
        }
    }
    let assigned: FastSet<&str> = set.iter().map(|&(_, name)| name).collect();
    let mut uses: Vec<(u32, &str)> = log
        .reads
        .iter()
        .map(|read| (read.start, &text[read.start as usize..read.end as usize]))
        .chain(set.iter().copied())
        .collect();
    uses.sort_unstable();
    let sources = !facts.imports.is_empty();
    let mut seen: FastSet<(Option<u32>, &str)> = FastSet::default();
    for (start, name) in uses {
        // A name that nothing here sets may come from a sourced script.
        let wanted = own.contains(name)
            || (sources
                && is_constant_name(name)
                && !assigned.contains(name)
                && !written.contains(name));
        if !wanted || scopes.hides(&locals, start as usize, name, false) {
            continue;
        }
        let scope = scopes.at(start as usize);
        if (scope.is_some() || !own.contains(name)) && seen.insert((scope, name)) {
            let line = lines.of(start as usize);
            facts.refs.push(value(name, None, scope, line, start));
        }
    }
}
