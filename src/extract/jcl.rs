//! Jobs of JCL (`.jcl`, `.prc`, `.proc`) and the definitions of CICS (`.csd`) and its screens
//! (`.bms`): jobs, procedures, steps, transactions, files, map sets and maps as declarations, with
//! the programs that they run. Names are looked up in `src/resolve/cobol.rs`.

use crate::domain::facts::{
    self, COBOL_NAME, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};

/// Programs of one step whose files are asked for a dataset.
const MOST_PROGRAMS: usize = 8;

/// Commands of a CSD that define nothing.
const COMMANDS: [&str; 16] = [
    "ADD",
    "ALTER",
    "APPEND",
    "CHECK",
    "COPY",
    "DELETE",
    "DISPLAY",
    "EXPAND",
    "EXTRACT",
    "INSTALL",
    "LIST",
    "MOVE",
    "REMOVE",
    "RENAME",
    "UPGRADE",
    "USERDEFINE",
];

fn declare(
    facts: &mut Facts,
    kind: SymKind,
    name: &str,
    lines: std::ops::Range<u32>,
    parent: Option<u32>,
    signature: String,
) -> u32 {
    facts.symbols.push(Symbol {
        kind: Some(kind),
        name: name.into(),
        parent,
        line: lines.start,
        end_line: lines.end,
        signature: facts::clip_space(&signature, 160).into(),
        exported: true,
        ..Symbol::default()
    });
    facts.symbols.len() as u32 - 1
}

fn push(facts: &mut Facts, kind: RefKind, form: &str, name: &str, line: u32, scope: Option<u32>) {
    facts.refs.push(Ref {
        kind,
        name: name.to_ascii_uppercase().as_str().into(),
        qualifier: Some(format!("{COBOL_NAME}{form}").into()),
        scope,
        line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    });
}

/// Operands end at the first blank outside of quotes.
fn operands(text: &str) -> &str {
    let mut quoted = false;
    let end = text.find(|ch| {
        quoted ^= ch == '\'';
        ch == ' ' && !quoted
    });
    &text[..end.unwrap_or(text.len())]
}

fn value<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    let mut quoted = false;
    let mut start = 0;
    let mut depth = 0_usize;
    let bytes = text.as_bytes();
    for at in 0..=bytes.len() {
        match bytes.get(at) {
            Some(b'\'') => quoted = !quoted,
            Some(b'(') if !quoted => depth += 1,
            Some(b')') if !quoted => depth = depth.saturating_sub(1),
            Some(b',') | None if !quoted && depth == 0 || at == bytes.len() => {
                let part = &text[start..at];
                let own = part
                    .get(..key.len())
                    .is_some_and(|own| own.eq_ignore_ascii_case(key));
                if own && part[key.len()..].starts_with('=') {
                    return Some(&part[key.len() + 1..]);
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    None
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'$' | b'#' | b'@'))
}

pub(super) fn extract(path: &str, text: &str) -> Facts {
    let mut facts = Facts::default();
    let (_, extension) = path.rsplit_once('.').unwrap_or((path, ""));
    match extension.to_ascii_lowercase().as_str() {
        "bms" => maps(text, &mut facts),
        "csd" => definitions(text, &mut facts),
        _ => jobs(path, text, &mut facts),
    }
    facts
}

/// Statements with their continued lines; data in the stream belongs to the step before.
fn jobs(path: &str, text: &str, facts: &mut Facts) {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| &line[..line.floor_char_boundary(72)])
        .collect();
    let count = lines.len() as u32;
    let file = path.rsplit('/').next().unwrap_or(path);
    let member = file.split('.').next().unwrap_or(file);
    // The job and the procedure inside of it.
    let mut job: Option<u32> = None;
    let mut procedure: Option<u32> = None;
    let mut step: Option<u32> = None;
    // The programs that the step runs and its datasets, which meet at its end.
    let mut programs: Vec<String> = Vec::new();
    let mut datasets: Vec<(String, u32)> = Vec::new();
    // The mark that ends data in the stream.
    let mut stream: Option<String> = None;
    // `DD DATA` holds statements of JCL, too.
    let mut statements = false;
    let mut at = 0;
    while at < lines.len() {
        let (line, number) = (lines[at], at as u32 + 1);
        at += 1;
        if let Some(end) = &stream {
            if line.starts_with(end.as_str())
                || line.starts_with("//") && end == "/*" && !statements
            {
                stream = None;
                if !line.starts_with("//") {
                    continue;
                }
            } else {
                programs.extend(run_program(facts, line, number, step));
                continue;
            }
        }
        let Some(statement) = line
            .strip_prefix("//")
            .filter(|rest| !rest.starts_with('*'))
        else {
            continue;
        };
        let label_end = statement.find(' ').unwrap_or(statement.len());
        let (label, rest) = statement.split_at(label_end);
        let rest = rest.trim_start();
        let (operation, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let mut text = operands(rest.trim_start()).to_owned();
        while at < lines.len() && lines[at].starts_with("//") {
            let open = text.matches('\'').count() % 2 == 1;
            let next = &lines[at][2..];
            if next.starts_with('*') {
                at += 1;
                continue;
            }
            if !(open || text.ends_with(',') && next.starts_with(' ')) {
                break;
            }
            text.push_str(operands(next.trim_start()));
            at += 1;
        }
        match operation.to_ascii_uppercase().as_str() {
            "JOB" => {
                let signature = format!("JOB {label}");
                procedure = None;
                job = Some(declare(
                    facts,
                    SymKind::Task,
                    label,
                    number..count,
                    None,
                    signature,
                ));
            }
            "PROC" => {
                let name = if label.is_empty() { member } else { label };
                let signature = format!("PROC {name}");
                procedure = Some(declare(
                    facts,
                    SymKind::Task,
                    name,
                    number..count,
                    job,
                    signature,
                ));
            }
            "PEND" => {
                join(facts, step.take(), &mut programs, &mut datasets);
                if let Some(ended) = procedure.take() {
                    facts.symbols[ended as usize].end_line = number;
                }
            }
            "EXEC" => {
                join(facts, step, &mut programs, &mut datasets);
                let program = value(&text, "PGM").unwrap_or("");
                let named = if label.is_empty() { program } else { label };
                let own = declare(
                    facts,
                    SymKind::Task,
                    if named.is_empty() { "EXEC" } else { named },
                    number..at as u32,
                    procedure.or(job),
                    format!("EXEC {text}"),
                );
                step = Some(own);
                let procedure = value(&text, "PROC").or_else(|| {
                    let first = text.split(',').next().unwrap_or("");
                    (program.is_empty() && is_name(first)).then_some(first)
                });
                if is_name(program) {
                    push(facts, RefKind::Run, "run", program, number, Some(own));
                    programs.push(program.to_ascii_uppercase());
                    // IMS runs the program that its parameter names.
                    if program.eq_ignore_ascii_case("DFSRRC00")
                        && let Some(parameters) = value(&text, "PARM")
                        && let Some(name) = parameters.trim_matches(['(', '\'']).split(',').nth(1)
                    {
                        push(facts, RefKind::Run, "run", name, number, Some(own));
                        programs.push(name.to_ascii_uppercase());
                    }
                } else if let Some(name) = procedure.filter(|name| is_name(name)) {
                    push(facts, RefKind::Run, "proc", name, number, Some(own));
                }
            }
            "DD" => {
                if is_name(label) {
                    datasets.push((label.to_owned(), number));
                }
                let first = text.split(',').next().unwrap_or("");
                if matches!(first, "*" | "DATA") {
                    let end = value(&text, "DLM").map_or("/*", |end| end.trim_matches(['\'', '"']));
                    stream = Some(end.to_owned());
                    statements = first == "DATA";
                }
                // `DSN=&SYSUID..CBL(HELLO)`
                let name = value(&text, "DSN")
                    .or_else(|| value(&text, "DSNAME"))
                    .unwrap_or("");
                if let Some((library, name)) =
                    name.strip_suffix(')').and_then(|name| name.split_once('('))
                    && is_name(name)
                    && name.starts_with(|ch: char| !ch.is_ascii_digit())
                {
                    let last = library
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase();
                    let job = last.starts_with("JCL") || last.starts_with("CNTL");
                    let source = ["CBL", "COB", "SOURCE", "SRC", "COPY"];
                    if job || source.iter().any(|kind| last.starts_with(kind)) {
                        let form = if job { "member\tjcl" } else { "member" };
                        push(facts, RefKind::Value, form, name, number, step);
                    }
                }
            }
            _ => {}
        }
    }
    join(facts, step, &mut programs, &mut datasets);
}

/// The files that the programs of a step assign to its datasets.
fn join(
    facts: &mut Facts,
    step: Option<u32>,
    programs: &mut Vec<String>,
    datasets: &mut Vec<(String, u32)>,
) {
    programs.sort_unstable();
    programs.dedup();
    programs.truncate(MOST_PROGRAMS);
    let named = programs.join(",");
    for (name, line) in datasets.drain(..).filter(|_| !named.is_empty()) {
        push(
            facts,
            RefKind::Value,
            &format!("dd\t{named}"),
            &name,
            line,
            step,
        );
    }
    programs.clear();
}

/// `RUN PROGRAM(ORDSUB) PLAN(ORDERS)` in the stream of a step that runs DB2.
fn run_program(facts: &mut Facts, line: &str, number: u32, scope: Option<u32>) -> Option<String> {
    let upper = line.to_ascii_uppercase();
    let rest = upper
        .trim_start()
        .strip_prefix("RUN")
        .map(str::trim_start)?;
    let rest = rest
        .strip_prefix("PROGRAM")
        .or_else(|| rest.strip_prefix("PROG"));
    let name = rest
        .and_then(|rest| rest.trim_start().strip_prefix('('))
        .and_then(|rest| rest.split(')').next())
        .map(str::trim);
    let name = name.filter(|name| is_name(name))?;
    push(facts, RefKind::Run, "run", name, number, scope);
    Some(name.to_owned())
}

/// `DEFINE TRANSACTION(ORD1) GROUP(ORDERS) PROGRAM(ORDCICS)`
fn definitions(text: &str, facts: &mut Facts) {
    let mut open: Option<(String, u32)> = None;
    for (number, line) in (1_u32..).zip(text.lines()) {
        if line.starts_with('*') {
            continue;
        }
        let upper = line.to_ascii_uppercase();
        let mut words = upper.split_whitespace();
        if words.next().is_some_and(|word| COMMANDS.contains(&word)) {
            open = None;
        }
        let mut from = 0;
        while let Some(at) = upper[from..].find('(') {
            let at = from + at;
            let end = upper[at..].find(')').map_or(upper.len(), |end| at + end);
            from = (end + 1).min(upper.len());
            let head = upper[..at].trim_end();
            let key = head
                .rsplit(|ch: char| !ch.is_ascii_alphanumeric())
                .next()
                .unwrap_or("");
            let name = line.get(at + 1..end).unwrap_or("").trim();
            let defined = head[..head.len() - key.len()]
                .trim_end()
                .ends_with("DEFINE");
            if defined {
                let kind = matches!(
                    key,
                    "TRANSACTION" | "FILE" | "PROGRAM" | "MAPSET" | "TDQUEUE" | "TSMODEL"
                );
                open = kind.then(|| {
                    let signature = format!("{key} {name}");
                    let own = declare(facts, SymKind::Op, name, number..number, None, signature);
                    (key.to_owned(), own)
                });
                if key == "PROGRAM"
                    && let Some((_, own)) = &open
                {
                    push(facts, RefKind::Run, "run", name, number, Some(*own));
                }
            } else if let Some((kind, own)) = &open {
                facts.symbols[*own as usize].end_line = number;
                if key == "PROGRAM" && kind == "TRANSACTION" && is_name(name) {
                    push(facts, RefKind::Run, "run", name, number, Some(*own));
                }
            }
        }
    }
}

/// `ORDSET DFHMSD`, `ORDMAP1 DFHMDI` and their fields.
fn maps(text: &str, facts: &mut Facts) {
    let mut set: Option<u32> = None;
    let mut map: Option<u32> = None;
    for (number, line) in (1_u32..).zip(text.lines()) {
        if line.starts_with(['*', ' ']) {
            continue;
        }
        let mut words = line.split_whitespace();
        let (Some(name), Some(operation)) = (words.next(), words.next()) else {
            continue;
        };
        let rest = words.next().unwrap_or("");
        let signature = format!("{operation} {rest}");
        match operation {
            // The end of a map set.
            "DFHMSD" if rest.contains("TYPE=FINAL") => continue,
            "DFHMSD" => {
                set = Some(declare(
                    facts,
                    SymKind::View,
                    name,
                    number..number,
                    None,
                    signature,
                ));
                map = None;
            }
            "DFHMDI" => {
                map = Some(declare(
                    facts,
                    SymKind::View,
                    name,
                    number..number,
                    set,
                    signature,
                ));
            }
            "DFHMDF" => {
                declare(facts, SymKind::Var, name, number..number, map, signature);
            }
            _ => continue,
        }
        for open in [set, map].into_iter().flatten() {
            facts.symbols[open as usize].end_line = number;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(path: &str, text: &str) -> (Vec<String>, Vec<String>) {
        let facts = extract(path, text);
        let symbols = facts
            .symbols
            .iter()
            .map(|it| format!("{} {} {}-{}", it.signature, it.name, it.line, it.end_line));
        let refs = facts.refs.iter().map(|it| {
            let form = it.qualifier.as_deref().unwrap_or("");
            let form = form.strip_prefix(COBOL_NAME).unwrap_or(form);
            let scope = it
                .scope
                .map_or("", |scope| &*facts.symbols[scope as usize].name);
            format!("{} {scope}: {form} {}", it.line, it.name)
        });
        (symbols.collect(), refs.collect())
    }

    #[test]
    fn steps_run_programs_and_give_them_datasets() {
        let (symbols, refs) = summary(
            "a.jcl",
            "//NIGHT JOB (A),'B EXEC PGM=NO'\n//* EXEC PGM=NO\n//LOAD EXEC PGM=MAIN,\n//  PARM='A, B'   EXEC PGM=NO\n//IN DD DSN=A.B,DISP=SHR\n//SRC DD DSN=&SYSUID..CBL(HELLO)\n//SYSIN DD *\n  EXEC PGM=NO\n/*\n//P EXEC DAILY,DAY=1\n//DB EXEC PGM=IKJEFT01\n//ROWS DD SYSOUT=*\n//SYSTSIN DD *\n  RUN PROGRAM(SUB) PLAN(X)\n//IMS EXEC PGM=DFSRRC00,PARM='BMP,LOADER,X'\n",
        );
        assert_eq!(
            symbols,
            [
                "JOB NIGHT NIGHT 1-15",
                "EXEC PGM=MAIN,PARM='A, B' LOAD 3-4",
                "EXEC DAILY,DAY=1 P 10-10",
                "EXEC PGM=IKJEFT01 DB 11-11",
                "EXEC PGM=DFSRRC00,PARM='BMP,LOADER,X' IMS 15-15"
            ]
        );
        assert_eq!(
            refs,
            [
                "3 LOAD: run MAIN",
                "6 LOAD: member HELLO",
                "5 LOAD: dd\tMAIN IN",
                "6 LOAD: dd\tMAIN SRC",
                "7 LOAD: dd\tMAIN SYSIN",
                "10 P: proc DAILY",
                "11 DB: run IKJEFT01",
                "14 DB: run SUB",
                "12 DB: dd\tIKJEFT01,SUB ROWS",
                "13 DB: dd\tIKJEFT01,SUB SYSTSIN",
                "15 IMS: run DFSRRC00",
                "15 IMS: run LOADER"
            ]
        );
    }

    #[test]
    fn a_procedure_inside_of_a_job_ends_at_its_pend() {
        let (symbols, refs) = summary(
            "a.jcl",
            "//JOBA JOB (A)\n//IN PROC\n//S1 EXEC PGM=ONE\n// PEND\n//S2 EXEC IN\n//D DD DATA\n//FAKE JOB (A)\n//F EXEC PGM=NO\n/*\n//S3 EXEC PGM=TWO\n",
        );
        assert_eq!(
            symbols,
            [
                "JOB JOBA JOBA 1-10",
                "PROC IN IN 2-4",
                "EXEC PGM=ONE S1 3-3",
                "EXEC IN S2 5-5",
                "EXEC PGM=TWO S3 10-10"
            ]
        );
        assert_eq!(refs, ["3 S1: run ONE", "5 S2: proc IN", "10 S3: run TWO"]);
    }

    #[test]
    fn definitions_and_maps_of_cics() {
        let (symbols, refs) = summary(
            "a.csd",
            "* DEFINE FILE(NO)\nDEFINE TRANSACTION(ORD1) GROUP(G)\n  PROGRAM(MAIN)\nDELETE PROGRAM(OLD) GROUP(G)\nDEFINE FILE(DAT) DSNAME(A.B)\n",
        );
        assert_eq!(symbols, ["TRANSACTION ORD1 ORD1 2-3", "FILE DAT DAT 5-5"]);
        assert_eq!(refs, ["3 ORD1: run MAIN"]);
        let (symbols, _) = summary(
            "a.BMS",
            "SET1 DFHMSD TYPE=MAP\nMAP1 DFHMDI SIZE=(24,80)\nF1 DFHMDF POS=(1,1)\n     DFHMDF POS=(2,1)\nSET1 DFHMSD TYPE=FINAL\n",
        );
        assert_eq!(
            symbols,
            [
                "DFHMSD TYPE=MAP SET1 1-3",
                "DFHMDI SIZE=(24,80) MAP1 2-3",
                "DFHMDF POS=(1,1) F1 3-3"
            ]
        );
    }
}
