//! COBOL programs and copybooks. A reader of divisions, entries and statements in fixed and free
//! format (`src/extract/cobol_words.rs`): programs, sections, paragraphs, files, data items,
//! conditions, cursors and entries as symbols. What a name means depends on the copybooks around
//! it, so names become references of their own form (`facts::COBOL_NAME`), resolved in
//! `src/resolve/cobol.rs`; every place stays in the file that holds it.

use super::cobol_words::{Kind, Words};
use crate::domain::facts::{
    self, COBOL_NAME, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind,
    SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use std::ops::Range;
use std::sync::OnceLock;

#[path = "cobol_procedure.rs"]
mod procedure;

const VERBS: &str = "ACCEPT ADD ALLOCATE ALTER CALL CANCEL CLOSE COMMIT COMPUTE CONTINUE DELETE \
    DISPLAY DIVIDE ENTRY EVALUATE EXHIBIT EXIT FREE GENERATE GO GOBACK IF INITIALIZE INITIATE \
    INSPECT INVOKE JSON MERGE MOVE MULTIPLY OPEN PERFORM RAISE READ READY RELEASE RESET RETURN \
    REWRITE ROLLBACK SEARCH SET SORT START STOP STRING SUBTRACT TERMINATE TRANSFORM UNLOCK \
    UNSTRING USE VALIDATE WHEN WRITE XML ELSE THEN NEXT END-IF END-PERFORM END-EVALUATE END-READ \
    END-WRITE END-CALL END-STRING END-UNSTRING END-COMPUTE END-ADD END-SUBTRACT END-MULTIPLY \
    END-DIVIDE END-SEARCH END-START END-REWRITE END-RETURN END-DELETE END-ACCEPT END-DISPLAY \
    END-XML END-JSON";
/// Words of COBOL, CICS and SQL that name no data where nothing declares them.
const RESERVED: &str = "ABS ADDRESS ADVANCING AFTER ALL ALPHABET ALPHABETIC ALPHABETIC-LOWER \
    ALPHABETIC-UPPER ALPHANUMERIC ALSO ALTERNATE AND ANY ARE ARGUMENT-NUMBER ARGUMENT-VALUE \
    ASCENDING ASSIGN AT ATTRIBUTE AUTO B-AND B-NOT B-OR B-SHIFT-L B-SHIFT-R B-XOR \
    BACKGROUND-COLOR BEEP BEFORE BELL BINARY BLANK BLINK BLOCK BY CHAINING CHARACTER CHARACTERS \
    CLASS CODE COL COLUMN COMMA COMMAND-LINE CONSOLE CONTENT CONVERTING CORR CORRESPONDING COUNT \
    CR CRT CURRENCY CURSOR CYCLE DATA DATE DAY DAY-OF-WEEK DEBUGGING DECIMAL-POINT DECLARATIVES \
    DEFAULT DELIMITED DELIMITER DEPENDING DESCENDING DFHRESP DFHVALUE DIBSEGM DIBSTAT DIVISION \
    DOWN DUPLICATES DYNAMIC EBCDIC EIBAID EIBCALEN EIBCPOSN EIBDATE EIBDS EIBFN EIBRCODE EIBREQID \
    EIBRESP EIBRESP2 EIBRSRCE EIBTASKN EIBTIME EIBTRMID EIBTRNID ENCODING END END-OF-PAGE \
    ENVIRONMENT ENVIRONMENT-NAME ENVIRONMENT-VALUE EOP EQUAL EQUALS ERASE ERROR ESCAPE EXCEPTION \
    EXCEPTION-STATUS EXCLUSIVE EXTEND EXTERNAL FALSE FILE FILLER FIRST FOR FOREGROUND-COLOR \
    FOREVER FROM FULL FUNCTION GIVING GLOBAL GREATER HIGH-VALUE HIGH-VALUES HIGHLIGHT I-O IN \
    INDEX INDEXED INITIAL INITIALIZED INPUT INTO INVALID IS JUSTIFIED KEY LAST LEADING LEFT \
    LENGTH LESS LINE LINES LINKAGE LOCK LOW-VALUE LOW-VALUES LOWLIGHT MINUS MODE NATIONAL NATIVE \
    NEAREST-EVEN NEGATIVE NESTED NO NOT NULL NULLS NUMBER NUMERIC NUMERIC-EDITED OF OFF OMITTED \
    ON OPTIONAL OR ORDER OTHER OUTPUT OVERFLOW PAGE PARAGRAPH PARSE PIC PICTURE POINTER POSITIVE \
    PRINTER PROCEDURE PROCEED PROCESSING PROGRAM PROMPT QUOTE QUOTES RANDOM RECORD RECORDS REEL \
    REFERENCE REMAINDER REPLACING REQUIRED RETURN-CODE RETURNING REVERSE-VIDEO REVERSED REWIND \
    RIGHT ROUNDED RUN SCREEN SECONDS SECTION SECURE SENTENCE SEPARATE SEQUENCE SEQUENTIAL \
    SHARING SIGN SIGNED SIZE SORT-RETURN SPACE SPACES SQLCODE SQLSTATE STANDARD STANDARD-1 STATIC \
    STATUS STDCALL STDERR STDIN STDOUT SYMBOLIC SYSERR SYSIN SYSIPT SYSOUT TALLY TALLYING TEST \
    THAN THROUGH THRU TIME TIMEOUT TIMES TO TOWARD-GREATER TOWARD-LESSER TRAILING TRUE UNBOUNDED \
    UNDERLINE UNIT UNSIGNED UNTIL UP UPDATE UPON USING VALUE VALUES VARYING WAIT WHEN-COMPILED \
    WITH WORDS XML-CODE XML-EVENT XML-TEXT YYYYDDD YYYYMMDD ZERO ZEROES ZEROS";
/// Words that start a clause of a data entry, so the entry has no name.
const CLAUSES: &str = "PIC PICTURE VALUE VALUES REDEFINES OCCURS USAGE COMP COMP-1 COMP-2 COMP-3 \
    COMP-4 COMP-5 COMP-6 COMP-X COMPUTATIONAL COMPUTATIONAL-3 BINARY PACKED-DECIMAL DISPLAY SIGN \
    JUSTIFIED JUST BLANK SYNC SYNCHRONIZED EXTERNAL GLOBAL IS INDEX POINTER BINARY-LONG \
    BINARY-CHAR BINARY-SHORT BINARY-DOUBLE BINARY-LONG-LONG FLOAT-LONG FLOAT-SHORT RENAMES BASED \
    ANY LINE COLUMN COL FROM TO USING CONSTANT TYPE LIKE FUNCTION-POINTER PROCEDURE-POINTER";
/// Groups that a name can state behind itself.
const MOST_QUALIFIERS: usize = 8;
/// Paragraphs whose text is a comment.
const NOTES: [&str; 7] = [
    "AUTHOR",
    "INSTALLATION",
    "DATE-WRITTEN",
    "DATE-COMPILED",
    "DATE-MODIFIED",
    "SECURITY",
    "REMARKS",
];

fn is_verb(word: &str) -> bool {
    static WORDS: OnceLock<FastSet<&str>> = OnceLock::new();
    WORDS
        .get_or_init(|| VERBS.split_whitespace().collect())
        .contains(word)
}

fn is_reserved(word: &str) -> bool {
    static WORDS: OnceLock<FastSet<&str>> = OnceLock::new();
    WORDS
        .get_or_init(|| RESERVED.split_whitespace().collect())
        .contains(word)
        || is_verb(word)
}

fn is_clause(word: &str) -> bool {
    static WORDS: OnceLock<FastSet<&str>> = OnceLock::new();
    WORDS
        .get_or_init(|| CLAUSES.split_whitespace().collect())
        .contains(word)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    Update,
}

impl Access {
    fn kind(self) -> RefKind {
        match self {
            Self::Read => RefKind::Value,
            Self::Write => RefKind::Write,
            Self::Update => RefKind::ReadWrite,
        }
    }
}

/// What a MOVE stores in a variable.
enum Stored {
    Literal(String),
    Variable(String),
    /// Spaces and their likes name nothing.
    Empty,
    Unknown,
}

/// A data item of a program with the groups around it.
struct Item {
    name: String,
    parent: Option<usize>,
    /// The literal of its VALUE.
    value: Option<String>,
    /// Something outside of the statements that name it can change it.
    shared: bool,
}

struct Program {
    symbol: u32,
    /// Everything that the program itself declares, by its name in capitals.
    names: FastMap<String, Vec<usize>>,
    items: Vec<Item>,
    /// The item of a symbol.
    places: FastMap<u32, usize>,
    /// What statements store: name, qualifiers and value.
    stores: Vec<(String, String, Stored)>,
    /// Variables that name a program: `call`, name, qualifiers, line and scope.
    calls: Vec<(String, String, String, u32, Option<u32>)>,
    functions: FastSet<String>,
    /// A copybook brings in statements that can change every item.
    copied: bool,
    section: Option<u32>,
    paragraph: Option<u32>,
}

struct Reader<'w> {
    words: &'w Words,
    facts: Facts,
    programs: Vec<Program>,
    /// Lines for other files: copybooks with their rules, the last lines of programs.
    stated: Vec<String>,
    last: u32,
    /// Open labels of a copybook, which has no program.
    open_section: Option<u32>,
    open_paragraph: Option<u32>,
}

pub(super) fn extract(text: &str) -> Facts {
    let words = Words::new(text);
    let mut reader = Reader {
        words: &words,
        facts: Facts::default(),
        programs: Vec::new(),
        stated: Vec::new(),
        last: super::count_lines(text.as_bytes()).max(1),
        open_section: None,
        open_paragraph: None,
    };
    reader.read();
    let Reader {
        mut facts, stated, ..
    } = reader;
    facts.lines = super::count_lines(text.as_bytes());
    if !stated.is_empty() {
        facts.source_identities = Some(
            vec![SourceIdentity {
                kind: SourceIdentityKind::CobolCopies,
                index: 0,
                identity: stated.join("\n"),
            }]
            .into_boxed_slice(),
        );
    }
    facts
}

impl Reader<'_> {
    fn read(&mut self) {
        let words = self.words;
        let count = words.count();
        let headed = (0..count).any(|at| self.is_boundary(at));
        if !headed {
            // A copybook: data entries, or the text of a procedure.
            let mut first = 0;
            while words.is(first, Kind::Period) || words.up(first) == "EXEC" {
                // A table of SQL stands in front of its fields.
                first = match words.up(first) {
                    "EXEC" => (first..count)
                        .find(|&at| words.up(at) == "END-EXEC")
                        .map_or(count, |end| end + 1),
                    _ => first + 1,
                };
            }
            let entries =
                is_level(words.up(first)) || matches!(words.up(first), "FD" | "SD" | "COPY");
            if words.up(0) == "SELECT" {
                self.environment(0);
            } else if entries {
                self.data(0);
            } else {
                self.procedure(0);
            }
            return;
        }
        let mut at = 0;
        while at < count {
            let word = words.up(at);
            if words.up(at + 1) == "DIVISION" && is_header(word) {
                let division = word.to_owned();
                let end = words.period(at);
                if division == "PROCEDURE" {
                    for at in at + 2..end {
                        self.operand(at, Access::Read, None);
                    }
                }
                at = match division.as_str() {
                    "PROCEDURE" => self.procedure(end + 1),
                    "DATA" => self.data(end + 1),
                    "ENVIRONMENT" => self.environment(end + 1),
                    _ => end + 1,
                };
                continue;
            }
            match word {
                "PROGRAM-ID" | "FUNCTION-ID" => {
                    at += 1;
                    while words.is(at, Kind::Period) {
                        at += 1;
                    }
                    self.program(at);
                    at = words.period(at) + 1;
                }
                "END" if matches!(words.up(at + 1), "PROGRAM" | "FUNCTION") => {
                    self.close(words.line(at));
                    at = words.period(at) + 1;
                }
                _ if NOTES.contains(&word) && words.is(at + 1, Kind::Period) => {
                    at += 2;
                    while at < count
                        && !(is_header(words.up(at)) && words.up(at + 1) == "DIVISION")
                        && !(NOTES.contains(&words.up(at)) && words.is(at + 1, Kind::Period))
                    {
                        at += 1;
                    }
                }
                _ => at += 1,
            }
        }
        while !self.programs.is_empty() {
            self.close(self.last);
        }
    }

    fn is_boundary(&self, at: usize) -> bool {
        let words = self.words;
        match words.up(at) {
            "PROGRAM-ID" | "FUNCTION-ID" => true,
            "END" => matches!(words.up(at + 1), "PROGRAM" | "FUNCTION"),
            word => is_header(word) && words.up(at + 1) == "DIVISION",
        }
    }

    /// Whether the word behind a level starts a clause, so the entry has no name. Some words are
    /// names in most compilers: `01 TYPE PIC 9.`
    fn is_unnamed(&self, at: usize) -> bool {
        let words = self.words;
        let soft = matches!(
            words.up(at),
            "TYPE"
                | "LIKE"
                | "CONSTANT"
                | "BASED"
                | "ANY"
                | "COL"
                | "LINE"
                | "FROM"
                | "TO"
                | "USING"
        );
        let named = soft && (words.is(at + 1, Kind::Period) || is_clause(words.up(at + 1)));
        is_clause(words.up(at)) && !named
    }

    fn declare(
        &mut self,
        kind: SymKind,
        at: usize,
        parent: Option<u32>,
        signature: Range<usize>,
    ) -> u32 {
        let words = self.words;
        let line = words.line(at);
        let end = words.line(signature.end.saturating_sub(1)).max(line);
        let written = words.written(signature);
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: words.stated(at).as_str().into(),
            parent,
            line,
            end_line: end,
            signature: facts::clip_space(&written, 160).into(),
            exported: true,
            ..Symbol::default()
        });
        self.facts.symbols.len() as u32 - 1
    }

    fn program(&mut self, at: usize) {
        let parent = self.programs.last().map(|program| program.symbol);
        let end = self.words.period(at);
        let common = (at..end).any(|at| self.words.up(at) == "COMMON");
        let symbol = self.declare(SymKind::Mod, at, parent, at..end);
        let record = &mut self.facts.symbols[symbol as usize];
        record.signature = format!(
            "PROGRAM-ID. {}{}",
            record.name,
            if common { " COMMON" } else { "" }
        )
        .into();
        if parent.is_none() {
            record.flags |= facts::FLAG_ENTRY;
        }
        self.programs.push(Program {
            symbol,
            names: FastMap::default(),
            items: Vec::new(),
            places: FastMap::default(),
            stores: Vec::new(),
            calls: Vec::new(),
            functions: FastSet::default(),
            copied: false,
            section: None,
            paragraph: None,
        });
    }

    fn close(&mut self, line: u32) {
        let Some(program) = self.programs.pop() else {
            return;
        };
        for open in [Some(program.symbol), program.section, program.paragraph]
            .into_iter()
            .flatten()
        {
            self.facts.symbols[open as usize].end_line = line;
        }
        let named = program.named();
        for ((form, variable, qualifiers, line, scope), (sure, names)) in
            program.calls.iter().zip(named)
        {
            let kind = procedure::named_kind(form);
            let known = if sure {
                form.clone()
            } else {
                format!("{form}?")
            };
            for name in names {
                self.push(kind, &known, &name, *line, *scope);
            }
            // A copybook can declare the variable with its value.
            if !program.names.contains_key(variable) {
                self.push(
                    kind,
                    &format!("{form}variable{qualifiers}"),
                    variable,
                    *line,
                    *scope,
                );
            }
        }
    }

    fn scope(&self) -> Option<u32> {
        match self.programs.last() {
            Some(program) => program
                .paragraph
                .or(program.section)
                .or(Some(program.symbol)),
            None => self.open_paragraph.or(self.open_section),
        }
    }

    fn push(&mut self, kind: RefKind, form: &str, name: &str, line: u32, scope: Option<u32>) {
        self.facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{COBOL_NAME}{form}").into()),
            scope,
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    /// `AMOUNT OF ORDER IN FILE-A`: the qualifiers behind a name and the index behind them.
    fn qualifiers(&self, at: usize) -> (String, usize) {
        let words = self.words;
        let mut found = String::new();
        let mut at = at + 1;
        // Groups nest up to 49 levels; names state one or two of them.
        let last = at + 2 * MOST_QUALIFIERS;
        while at < last && matches!(words.up(at), "OF" | "IN") && words.is_name(at + 1) {
            found.push('.');
            found.push_str(words.up(at + 1));
            at += 2;
        }
        (found, at)
    }

    /// A name of data that is read or written; returns the index behind it.
    fn operand(&mut self, at: usize, access: Access, stored: Option<Stored>) -> usize {
        let words = self.words;
        let word = words.up(at);
        let known = self
            .programs
            .last()
            .is_some_and(|program| program.names.contains_key(word));
        if !words.is_name(at) || !known && is_reserved(word) {
            return at + 1;
        }
        let (qualifiers, behind) = self.qualifiers(at);
        let line = words.line(at);
        let scope = self.scope();
        self.push(
            access.kind(),
            &format!("data{qualifiers}"),
            word,
            line,
            scope,
        );
        // `AMOUNT OF NEW-ORDER` reads the group, too.
        for group in (at + 2..behind).step_by(2) {
            let (outer, _) = self.qualifiers(group);
            self.push(
                RefKind::Value,
                &format!("data{outer}"),
                words.up(group),
                words.line(group),
                scope,
            );
        }
        // `P(2:3)` changes a part of the value.
        let part = words.up(behind) == "("
            && (behind..words.count().min(behind + 16))
                .take_while(|&at| words.up(at) != ")")
                .any(|at| words.up(at) == ":");
        if access != Access::Read
            && let Some(program) = self.programs.last_mut()
        {
            let stored = stored.filter(|_| !part).unwrap_or(Stored::Unknown);
            program.stores.push((word.to_owned(), qualifiers, stored));
        }
        behind
    }

    /// `COPY ORDREC IN LIB REPLACING ==:TAG:== BY ==WS==.` at `at`; returns the index behind it.
    fn copy(&mut self, at: usize, scope: Option<u32>) -> usize {
        let words = self.words;
        let end = words.period(at);
        let name = words.stated(at + 1);
        let mut scan = at + 2;
        let mut name = name;
        if matches!(words.up(scan), "OF" | "IN") {
            name = format!("{}/{name}", words.stated(scan + 1));
            scan += 2;
        }
        if words.up(scan) == "SUPPRESS" {
            scan += 1;
        }
        let replacing = words.up(scan) == "REPLACING";
        // Text in a comment paragraph that merely holds the word has no member name.
        let end = if replacing || scan == end {
            end
        } else {
            scan - 1
        };
        let rules = if replacing {
            self.rules(scan + 1..end)
        } else {
            String::new()
        };
        self.include(&name, words.line(at + 1), scope, &rules);
        if replacing {
            // `REPLACING COND BY ==TOTAL > LIMIT==`: what the text names is used here.
            // A part of names is no name: `LEADING ==A== BY ==B==`, `==:TAG:== BY ==WS==`.
            let named = |index: usize| {
                words.up(index - 1) == "BY"
                    && !matches!(words.up(index.saturating_sub(3)), "LEADING" | "TRAILING")
                    && !words.text(index - 2).contains([':', '('])
            };
            for index in (scan + 3..end).filter(|&index| named(index)) {
                for (name, line) in words.inner(index) {
                    if !is_reserved(&name) {
                        let scope = self.scope();
                        self.push(RefKind::Value, "data", &name, line, scope);
                    }
                }
            }
        }
        end + 1
    }

    fn include(&mut self, name: &str, line: u32, scope: Option<u32>, rules: &str) {
        let owner = scope.filter(|&scope| {
            // The item in front of a COPY holds the entries of the copybook.
            self.facts.symbols[scope as usize].kind() != SymKind::Var
        });
        let owner = owner.or_else(|| self.programs.last().map(|program| program.symbol));
        self.push(RefKind::Path, "copy", name, line, owner);
        let text =
            |symbol: Option<u32>| symbol.map_or_else(String::new, |symbol| symbol.to_string());
        let program = self.programs.last().map(|program| program.symbol);
        self.stated.push(format!(
            "{name}\t{line}\t{}\t{}\t{rules}",
            text(scope),
            text(program)
        ));
    }

    /// `==:TAG:== BY ==WS== LEADING ==A== BY ==B== C BY D` as `:TAG:=WS|<A=B|=C=D`.
    fn rules(&self, range: Range<usize>) -> String {
        let words = self.words;
        let mut rules = Vec::new();
        let mut at = range.start;
        while at < range.end {
            let mode = match words.up(at) {
                "LEADING" => "<",
                "TRAILING" => ">",
                _ => "",
            };
            at += usize::from(!mode.is_empty());
            let old = at;
            at += 1;
            if words.up(at) != "BY" {
                break;
            }
            let new = at + 1;
            at += 2;
            let side = |at: usize| words.text(at).trim().to_ascii_uppercase();
            // Several words never stand for one name.
            if !side(old).contains(' ') && !side(new).contains(' ') {
                // Marks as `:TAG:` stand inside of words, everything else is a word of its own.
                let part = !mode.is_empty() || side(old).contains([':', '(']);
                let whole = if part { "" } else { "=" };
                rules.push(format!("{mode}{whole}{}={}", side(old), side(new)));
            }
            while at < range.end && matches!(words.up(at), "OF" | "IN") {
                at += 2;
            }
        }
        rules.join("|")
    }

    fn environment(&mut self, mut at: usize) -> usize {
        let words = self.words;
        while at < words.count() && !self.is_boundary(at) {
            match words.up(at) {
                "COPY" => {
                    at = self.copy(at, None);
                    continue;
                }
                "FUNCTION" => {
                    let name = words.up(at + 1).to_owned();
                    if let Some(program) = self.programs.last_mut() {
                        program.functions.insert(name);
                    }
                }
                "SELECT" => at = self.select(at),
                _ => {}
            }
            at += 1;
        }
        at
    }

    /// `SELECT ORDER-FILE ASSIGN TO ORDFILE FILE STATUS IS WS-STATUS.`
    fn select(&mut self, at: usize) -> usize {
        let words = self.words;
        let end = words.period(at);
        let name = at + 1 + usize::from(words.up(at + 1) == "OPTIONAL");
        let parent = self.programs.last().map(|program| program.symbol);
        self.declare(SymKind::Var, name, parent, at..end);
        self.note(name);
        let mut role = "";
        for index in name + 1..end {
            match words.up(index) {
                word @ ("ASSIGN" | "STATUS" | "KEY") => role = word,
                "ALTERNATE" | "ORGANIZATION" | "ACCESS" | "RESERVE" | "PADDING" | "LOCK"
                | "SHARING" => role = "",
                "OF" | "IN" => {}
                word if words.is_name(index)
                    && matches!(role, "STATUS" | "KEY")
                    && !is_reserved(word)
                    && !matches!(words.up(index - 1), "OF" | "IN") =>
                {
                    let access = if role == "STATUS" {
                        Access::Write
                    } else {
                        Access::Read
                    };
                    self.operand(index, access, None);
                }
                _ => {}
            }
        }
        end
    }

    fn note(&mut self, at: usize) {
        let name = self.words.stated(at).to_ascii_uppercase();
        if let Some(program) = self.programs.last_mut() {
            program.names.entry(name).or_default();
        }
    }

    fn data(&mut self, mut at: usize) -> usize {
        let words = self.words;
        // Open items with their levels, and the file whose record follows. An unnamed one of a
        // copybook has no symbol around it.
        let mut open: Vec<(Option<u32>, u32)> = Vec::new();
        let mut record: Option<u32> = None;
        let mut area = String::new();
        while at < words.count() && !self.is_boundary(at) {
            if words.is(at, Kind::Period) {
                at += 1;
                continue;
            }
            let word = words.up(at);
            if words.up(at + 1) == "SECTION" {
                area = word.to_owned();
                open.clear();
                record = None;
                at = words.period(at) + 1;
                continue;
            }
            match word {
                "COPY" => {
                    // The entries belong to the innermost group; an item with a picture is none.
                    let group =
                        open.iter()
                            .rev()
                            .filter_map(|&(symbol, _)| symbol)
                            .find(|&symbol| {
                                let written = &self.facts.symbols[symbol as usize].signature;
                                !written.split(' ').any(|word| {
                                    word.eq_ignore_ascii_case("PIC")
                                        || word.eq_ignore_ascii_case("PICTURE")
                                })
                            });
                    let scope = group.or(record);
                    at = self.copy(at, scope);
                    continue;
                }
                "EXEC" | "EXECUTE" => {
                    at = self.block(at);
                    continue;
                }
                _ => {}
            }
            let end = (at + 1..words.count())
                .find(|&at| {
                    words.is(at, Kind::Period)
                        || matches!(words.up(at), "COPY" | "EXEC" | "EXECUTE")
                        || self.is_boundary(at)
                })
                .unwrap_or(words.count());
            if matches!(word, "FD" | "SD" | "RD" | "CD") && end > at + 1 {
                record = Some(self.file_entry(at, end));
                open.clear();
            } else if is_level(word) {
                self.item(at, end, &area, &mut open, record);
            }
            at = end + usize::from(words.is(end, Kind::Period));
        }
        at
    }

    /// `FD ORDER-FILE ...`: the SELECT declares the file, the FD describes it.
    fn file_entry(&mut self, at: usize, end: usize) -> u32 {
        let words = self.words;
        let name = words.up(at + 1).to_owned();
        let program = self.programs.last().map(|program| program.symbol);
        let known = self.facts.symbols.iter().rposition(|symbol| {
            symbol.parent == program
                && symbol.name.eq_ignore_ascii_case(&name)
                && symbol.signature.starts_with("SELECT")
        });
        let scope = program;
        // `DATA RECORD IS ORDER-ROW`, `DEPENDING ON ROW-LENGTH`
        for index in at + 2..end {
            let before = words.up(index - 1);
            if matches!(before, "ON" | "RECORD" | "IS" | "ARE" | "RECORDS") {
                self.operand(index, Access::Read, None);
            }
        }
        if let Some(known) = known {
            self.push(RefKind::Value, "data", &name, words.line(at + 1), scope);
            return known as u32;
        }
        self.note(at + 1);
        self.declare(SymKind::Var, at + 1, program, at..end)
    }

    /// One data entry: level, name and clauses.
    fn item(
        &mut self,
        at: usize,
        end: usize,
        area: &str,
        open: &mut Vec<(Option<u32>, u32)>,
        record: Option<u32>,
    ) {
        let words = self.words;
        let level: u32 = words.up(at).parse().unwrap_or(0);
        let name = at + 1;
        let named = name < end
            && words.is_name(name)
            && !self.is_unnamed(name)
            && words.up(name) != "FILLER";
        let program = self.programs.last().map(|program| program.symbol);
        let parent = match level {
            88 => open.last().and_then(|&(symbol, _)| symbol),
            66 | 77 | 78 => {
                open.clear();
                None
            }
            _ => {
                while open.last().is_some_and(|&(_, known)| known >= level) {
                    open.pop();
                }
                open.last().and_then(|&(symbol, _)| symbol).or(record)
            }
        };
        let words_of = |word: &str| (at..end).any(|at| words.up(at) == word);
        let constant = level == 78 || level == 88 || words_of("CONSTANT");
        let shared = matches!(area, "LINKAGE") || words_of("EXTERNAL") || words_of("GLOBAL");
        let mut symbol = None;
        if named {
            self.note(name);
            let kind = if constant {
                SymKind::Const
            } else {
                SymKind::Var
            };
            let own = self.declare(kind, name, parent.or(program), at..end);
            self.facts.symbols[own as usize].line = words.line(name);
            symbol = Some(own);
            if let Some(program) = self.programs.last_mut() {
                let place = program.items.len();
                program.items.push(Item {
                    name: words.up(name).to_owned(),
                    parent: parent
                        .and_then(|parent| program.places.get(&parent))
                        .copied(),
                    value: None,
                    shared,
                });
                program.places.insert(own, place);
                let known = program.names.entry(words.up(name).to_owned()).or_default();
                known.push(place);
            }
        }
        let mut role = "";
        let mut index = name + usize::from(named || words.up(name) == "FILLER");
        while index < end {
            let word = words.up(index);
            match word {
                "VALUE" | "VALUES" => role = "VALUE",
                "REDEFINES" => {
                    let scope = symbol.or(program);
                    let target = words.up(index + 1).to_owned();
                    self.push(
                        RefKind::Value,
                        "redefines",
                        &target,
                        words.line(index + 1),
                        scope,
                    );
                    // Both names stand for the same bytes.
                    if let Some(program) = self.programs.last_mut() {
                        let last = program.items.len();
                        let known = program.names.get(&target).into_iter().flatten();
                        if let Some(place) = known.copied().rfind(|&at| at + 1 < last) {
                            program.items[place].shared = true;
                        }
                        if symbol.is_some() {
                            program.items[last - 1].shared = true;
                        }
                    }
                    index += 1;
                    role = "";
                }
                "DEPENDING" | "KEY" | "RENAMES" | "INDEXED" | "LIKE" | "THRU" | "THROUGH"
                    if role != "VALUE" =>
                {
                    role = "NAMES";
                    if word == "INDEXED" {
                        role = "INDEXED";
                    }
                }
                "OCCURS" => role = "NAMES",
                "PIC" | "PICTURE" | "USAGE" => role = "",
                "IS" | "BY" | "ON" | "ARE" | "OF" | "IN" => {}
                _ if is_clause(word) => role = "",
                _ if role == "VALUE" && words.is(index, Kind::Text) => {
                    if named
                        && let Some(value) = words.literal(index)
                        && let Some(item) = self
                            .programs
                            .last_mut()
                            .and_then(|program| program.items.last_mut())
                    {
                        item.value.get_or_insert_with(|| value.trim().to_owned());
                    }
                }
                _ if !words.is_name(index) || is_reserved(word) => {}
                _ if role == "INDEXED" => {
                    self.note(index);
                    self.declare(
                        SymKind::Var,
                        index,
                        symbol.or(parent).or(program),
                        index..index + 1,
                    );
                }
                _ if role == "NAMES" || role == "VALUE" || area == "SCREEN" => {
                    let written = area == "SCREEN" && matches!(words.up(index - 1), "TO" | "USING");
                    let access = if written { Access::Write } else { Access::Read };
                    index = self.operand(index, access, None);
                    continue;
                }
                _ => {}
            }
            index += 1;
        }
        if !matches!(level, 66 | 77 | 78 | 88) {
            // The parts of a FILLER belong to what is around it.
            open.push((symbol.or(parent).or(program), level));
        }
    }
}

impl Program {
    /// Whether every value of a variable that names something is known, and the known ones, for
    /// each call through a variable.
    fn named(&self) -> Vec<(bool, Vec<String>)> {
        if self.calls.is_empty() {
            return Vec::new();
        }
        let mut open: Vec<bool> = self
            .items
            .iter()
            .map(|item| item.shared || self.copied)
            .collect();
        let mut stored: FastMap<usize, Vec<&Stored>> = FastMap::default();
        for (name, qualifiers, value) in &self.stores {
            for place in self.find(name, qualifiers) {
                stored.entry(place).or_default().push(value);
                if matches!(value, Stored::Empty) {
                    continue;
                }
                // A part that changes changes the groups around it.
                let mut above = self.items[place].parent;
                while let Some(place) = above {
                    open[place] = true;
                    above = self.items[place].parent;
                }
            }
        }
        // What changes a group changes its parts; a group stands in front of them.
        let mut moved = vec![false; self.items.len()];
        for place in 0..self.items.len() {
            let written = stored
                .get(&place)
                .is_some_and(|values| values.iter().any(|it| !matches!(it, Stored::Empty)));
            if let Some(parent) = self.items[place].parent {
                open[place] |= moved[parent];
            }
            moved[place] = written
                || self.items[place].shared
                || self.items[place].parent.is_some_and(|parent| moved[parent]);
        }
        self.calls
            .iter()
            .map(|(_, name, qualifiers, ..)| {
                let mut todo = self.find(name, qualifiers);
                let mut seen: FastSet<usize> = FastSet::default();
                let mut sure = todo.len() == 1;
                let mut names: Vec<String> = Vec::new();
                while let Some(place) = todo.pop() {
                    if !seen.insert(place) {
                        continue;
                    }
                    sure &= !open[place];
                    names.extend(self.items[place].value.clone());
                    for value in stored.get(&place).into_iter().flatten() {
                        match value {
                            Stored::Literal(name) => names.push(name.trim().to_owned()),
                            Stored::Variable(name) => {
                                let found = self.find(name, "");
                                sure &= found.len() == 1;
                                todo.extend(found);
                            }
                            Stored::Empty => {}
                            Stored::Unknown => sure = false,
                        }
                    }
                }
                names.retain(|name| !name.is_empty());
                names.sort_unstable();
                names.dedup();
                (sure && !names.is_empty(), names)
            })
            .collect()
    }

    /// The items of a name in the groups that `.GROUP.OUTER` states.
    fn find(&self, name: &str, qualifiers: &str) -> Vec<usize> {
        let known = self.names.get(name).into_iter().flatten().copied();
        known
            .filter(|&place| {
                let mut wanted = qualifiers
                    .split('.')
                    .filter(|part| !part.is_empty())
                    .peekable();
                let mut above = self.items[place].parent;
                while let Some(group) = above {
                    if wanted.peek() == Some(&self.items[group].name.as_str()) {
                        wanted.next();
                    }
                    above = self.items[group].parent;
                }
                wanted.peek().is_none()
            })
            .collect()
    }
}

fn is_header(word: &str) -> bool {
    matches!(
        word,
        "IDENTIFICATION" | "ID" | "ENVIRONMENT" | "DATA" | "PROCEDURE"
    )
}

fn is_level(word: &str) -> bool {
    (1..3).contains(&word.len()) && word.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(text: &str) -> (Vec<String>, Vec<String>, String) {
        let facts = extract(text);
        let symbols = facts.symbols.iter().map(|it| {
            let parent = it
                .parent
                .map_or("", |parent| &*facts.symbols[parent as usize].name);
            format!("{parent}/{} {}-{}", it.name, it.line, it.end_line)
        });
        let refs = facts.refs.iter().map(|it| {
            let form = it.qualifier.as_deref().unwrap_or("");
            let form = form.strip_prefix(COBOL_NAME).unwrap_or(form);
            let scope = it
                .scope
                .map_or("", |scope| &*facts.symbols[scope as usize].name);
            format!("{} {scope}: {form} {} {:?}", it.line, it.name, it.kind)
        });
        let lines = facts.source_identities.as_deref().unwrap_or_default();
        let stated = lines
            .first()
            .map_or(String::new(), |it| it.identity.clone());
        (symbols.collect(), refs.collect(), stated)
    }

    /// The first entry of a copybook has no name and no program around it.
    #[test]
    fn unnamed_groups_of_a_copybook_own_nothing() {
        assert!(summary("01 FILLER.\n  COPY Lib.\n").0.is_empty());
        let (symbols, _, _) = summary(
            "01 FILLER.\n  05 Rows-1.\n    10 Id PIC X.\n01 FILLER PIC X.\n  88 Ok VALUE 'Y'.\n01 Total PIC 9.\n",
        );
        assert_eq!(
            symbols,
            ["/Rows-1 2-2", "Rows-1/Id 3-3", "/Ok 5-5", "/Total 6-6"]
        );
    }

    #[test]
    fn a_program_with_its_data_and_statements() {
        let (symbols, refs, stated) = summary(
            "ID DIVISION.\nPROGRAM-ID. Main.\nAUTHOR. CALL 'NO'.\nENVIRONMENT DIVISION.\nSELECT Rows ASSIGN TO ROWS FILE STATUS IS Code-1.\nDATA DIVISION.\nFILE SECTION.\nFD Rows. 01 Row.\n  05 Id PIC 9(4).\n  05 FILLER. 10 Name PIC X VALUE 'a'.\n  05 Key-1 REDEFINES Id PIC X(4).\nWORKING-STORAGE SECTION.\n01 Code-1 PIC XX. 88 Ok VALUE '00'.\n01 Next-1 PIC X(8) VALUE 'SUB'.\nCOPY Lib REPLACING ==:T:== BY ==W== LEADING ==A== BY ==B== C BY D.\nPROCEDURE DIVISION.\nFirst-1 SECTION.\nStart-1.\n  PERFORM Load OF First-1 THRU Load-End 2 TIMES\n  PERFORM Id TIMES MOVE Id TO Name OF Row END-PERFORM\n  CALL Next-1 USING Row\n  IF Ok GO TO Load-End.\nLoad.\n  READ Rows INTO Row AT END SET Ok TO TRUE.\nLoad-End.\n  EXEC CICS XCTL PROGRAM('X') COMMAREA(Row) END-EXEC\n  EXEC SQL SELECT A INTO :Id FROM S.T WHERE B = :Name END-EXEC.\nEND PROGRAM Main.\n",
        );
        assert_eq!(
            symbols,
            [
                "/Main 2-28",
                "Main/Rows 5-5",
                "Rows/Row 8-8",
                "Row/Id 9-9",
                "Row/Name 10-10",
                "Row/Key-1 11-11",
                "Main/Code-1 13-13",
                "Code-1/Ok 13-13",
                "Main/Next-1 14-14",
                "Main/First-1 17-28",
                "First-1/Start-1 18-22",
                "First-1/Load 23-24",
                "First-1/Load-End 25-28"
            ]
        );
        assert_eq!(
            refs,
            [
                "5 Main: data CODE-1 Write",
                "8 Main: data ROWS Value",
                "11 Key-1: redefines ID Value",
                "15 Main: copy Lib Path",
                "15 Main: data D Value",
                "19 Start-1: range.FIRST-1\tLOAD-END LOAD Call",
                "20 Start-1: data ID Value",
                "20 Start-1: data ID Value",
                "20 Start-1: data.ROW NAME Write",
                "20 Start-1: data ROW Value",
                "21 Start-1: data NEXT-1 Value",
                "21 Start-1: data ROW ReadWrite",
                "22 Start-1: data OK Value",
                "22 Start-1: label LOAD-END Call",
                "24 Load: data ROWS Value",
                "24 Load: data ROW Write",
                "24 Load: data OK Write",
                "26 Load-End: call X Call",
                "26 Load-End: data ROW Value",
                "27 Load-End: data ID Write",
                "27 Load-End: r.S T Query",
                "27 Load-End: data NAME Value",
                "21 Start-1: call SUB Call"
            ]
        );
        assert_eq!(stated, "Lib\t15\t\t0\t:T:=W|<A=B|=C=D");
    }

    #[test]
    fn a_variable_that_input_changes_names_a_program_for_no_sure() {
        let (_, refs, _) = summary(
            "PROGRAM-ID. A.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P PIC X VALUE 'ONE'.\n01 Q PIC X VALUE 'TWO'.\n01 G. 05 R PIC X VALUE 'THREE'.\nPROCEDURE DIVISION.\n  ACCEPT P\n  MOVE 'FOUR' TO Q\n  CALL P CALL Q CALL R CALL Z.\n",
        );
        let calls: Vec<&String> = refs.iter().filter(|it| it.contains(" call")).collect();
        assert_eq!(
            calls,
            [
                "10 A: call? ONE Call",
                "10 A: call FOUR Call",
                "10 A: call TWO Call",
                "10 A: call THREE Call",
                "10 A: callvariable Z Call"
            ]
        );
    }

    #[test]
    fn copybooks_hold_entries_or_statements() {
        let (symbols, refs, _) = summary("       01  ROW.\n           05  :T:-ID PIC 9.\n");
        assert_eq!(symbols, ["/ROW 1-1", "ROW/:T:-ID 2-2"]);
        assert!(refs.is_empty());
        let (symbols, refs, _) =
            summary("           MOVE 1 TO :T:-ID.\n       SHOW.\n           DISPLAY :T:-ID.\n");
        assert_eq!(symbols, ["/SHOW 2-3"]);
        assert_eq!(refs, ["1 : data :T:-ID Write", "3 SHOW: data :T:-ID Value"]);
    }

    #[test]
    fn cut_programs_end() {
        let text = include_str!("../../tests/fixtures/resolve/cobol-names/cbl/ORDMAIN.cbl");
        for end in (0..=text.len()).step_by(7) {
            extract(&text[..end]);
            extract(&text[end..]);
        }
        for part in [
            "PROGRAM-ID. A. ",
            "01 A. ",
            "PERFORM A THRU B ",
            "COPY A REPLACING ==B== BY ",
            "EXEC SQL DECLARE ",
            "EXEC CICS A(",
            "A OF ",
            "MOVE A TO ",
            "IF (",
        ] {
            extract(&format!("PROCEDURE DIVISION. {}", part.repeat(10_000)));
            extract(&part.repeat(10_000));
        }
    }

    #[test]
    fn a_program_name_that_something_else_changes_is_a_guess() {
        let calls = |data: &str, code: &str| -> Vec<String> {
            let text = format!(
                "PROGRAM-ID. A.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n{data}\nPROCEDURE DIVISION.\nM.\n{code}\n"
            );
            let (_, refs, _) = summary(&text);
            let calls = refs
                .iter()
                .filter_map(|it| it.split_once(": call").map(|(_, rest)| rest));
            calls.map(str::to_owned).collect()
        };
        let group = "01 H PIC X(8). 01 G. 05 P PIC X(8) VALUE 'ONE'.";
        for (data, code, expected) in [
            (group, "CALL P.", vec![" ONE Call"]),
            (group, "MOVE H TO G CALL P.", vec!["? ONE Call"]),
            (group, "ACCEPT G CALL P.", vec!["? ONE Call"]),
            (group, "MOVE SPACES TO G CALL P.", vec![" ONE Call"]),
            (group, "COPY SETP. CALL P.", vec!["? ONE Call"]),
            (group, "MOVE 'TWO' TO P(2:3) CALL P.", vec!["? ONE Call"]),
            (
                "01 G. 05 P PIC X(8) VALUE 'ONE'. 01 G2 REDEFINES G. 05 Q PIC X(8).",
                "MOVE 'TWO' TO Q CALL P.",
                vec!["? ONE Call"],
            ),
            (
                "01 A1. 05 P PIC X VALUE 'ONE'. 01 B1. 05 P PIC X VALUE 'TWO'.",
                "CALL P OF B1.",
                vec![" TWO Call"],
            ),
            (
                "01 P PIC X VALUE 'ONE' GLOBAL.",
                "CALL P.",
                vec!["? ONE Call"],
            ),
        ] {
            assert_eq!(calls(data, code), expected, "{data} {code}");
        }
        // A long chain of values ends.
        let items: String = (0..20_000).map(|at| format!("01 V{at} PIC X. ")).collect();
        let moves: String = (1..20_000)
            .map(|at| format!("MOVE V{} TO V{at} ", at - 1))
            .collect();
        assert!(
            calls(&items, &format!("MOVE 'ONE' TO V0 {moves} CALL V19999."))
                .contains(&" ONE Call".to_owned())
        );
    }

    #[test]
    fn names_that_compilers_allow_and_tables_of_sql() {
        let (symbols, refs, _) = summary(
            "PROGRAM-ID. A.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TYPE PIC 9.\n01 READY PIC 9.\n01 USAGE COMP.\nPROCEDURE DIVISION.\nM.\n  MOVE TYPE TO READY.\n  COMPUTE TYPE = TYPE * .5.\n  EXEC SQL SELECT EXTRACT(YEAR FROM DAY-1) FROM S.T1 A, T2 WHERE X IN (SELECT Y FROM T3) END-EXEC.\n",
        );
        assert_eq!(
            symbols,
            ["/A 2-11", "A/TYPE 4-4", "A/READY 5-5", "A/M 8-11"]
                .map(|it| it.replace("2-11", "1-11"))
        );
        assert_eq!(
            refs,
            [
                "9 M: data TYPE Value",
                "9 M: data READY Write",
                "10 M: data TYPE Write",
                "10 M: data TYPE Value",
                "11 M: r.S T1 Query",
                "11 M:  T2 Query",
                "11 M:  T3 Query"
            ]
        );
    }
}
