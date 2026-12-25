//! The procedure division of COBOL (`src/extract/cobol.rs`): sections and paragraphs, statements
//! with what they call, read and write, and the blocks of CICS and SQL.

use super::*;

/// Options of CICS that give a value back.
const GIVEN_BACK: [&str; 8] = [
    "INTO", "RESP", "RESP2", "ABCODE", "SET", "NUMITEMS", "TOKEN", "FLENGTH",
];

impl Reader<'_> {
    pub(super) fn procedure(&mut self, mut at: usize) -> usize {
        let words = self.words;
        let mut starts = true;
        while at < words.count() && !self.is_boundary(at) {
            if words.is(at, Kind::Period) {
                starts = true;
                at += 1;
                continue;
            }
            let word = words.up(at);
            if starts && words.is(at, Kind::Word) {
                if word == "DECLARATIVES" || word == "END" && words.up(at + 1) == "DECLARATIVES" {
                    at = words.period(at) + 1;
                    continue;
                }
                if words.up(at + 1) == "SECTION" {
                    self.label(at, true);
                    at = words.period(at) + 1;
                    continue;
                }
                let header = words.is(at + 1, Kind::Period) && !is_verb(word);
                if header && !matches!(word, "END-EXEC" | "EJECT" | "SKIP1" | "SKIP2" | "SKIP3") {
                    self.label(at, false);
                    at += 2;
                    continue;
                }
            }
            starts = false;
            match word {
                "COPY" => {
                    let scope = self.scope();
                    if let Some(program) = self.programs.last_mut() {
                        program.copied = true;
                    }
                    at = self.copy(at, scope);
                    // The copybook can end with a period and hold paragraphs.
                    starts = true;
                    continue;
                }
                "EXEC" | "EXECUTE" => {
                    at = self.block(at);
                    continue;
                }
                _ => {}
            }
            let end = (at + 1..words.count())
                .find(|&next| {
                    words.is(next, Kind::Period)
                        || matches!(words.up(next), "EXEC" | "EXECUTE" | "COPY")
                        || is_verb(words.up(next))
                            && !self.is_operand(next)
                            && !self.declares(words.up(next))
                })
                .unwrap_or(words.count());
            self.statement(at, end);
            at = end;
        }
        at
    }

    /// `READY` is a name where the program declares it.
    fn declares(&self, word: &str) -> bool {
        let program = self.programs.last();
        program.is_some_and(|program| program.names.contains_key(word))
    }

    /// Verbs that stand inside of another statement.
    fn is_operand(&self, at: usize) -> bool {
        let words = self.words;
        let before = words.up(at - 1);
        if before == "FUNCTION" {
            return true;
        }
        match words.up(at) {
            "EXIT" | "STOP" => before == "UNTIL",
            "PERFORM" => before == "EXIT" && words.up(at.saturating_sub(2)) != "UNTIL",
            "START" => matches!(before, "READ" | "SEARCH"),
            "NEXT" => {
                matches!(before, "READ" | "SEARCH") || matches!(words.up(at + 1), "RECORD" | "INTO")
            }
            "RETURN" => before == "EXIT",
            "DELETE" => before == "FILE",
            "ENTRY" => before == "TO",
            _ => false,
        }
    }

    /// A section or a paragraph; it ends in front of the next one.
    fn label(&mut self, at: usize, section: bool) {
        let words = self.words;
        let line = words.line(at);
        let (parent, ended) = match self.programs.last_mut() {
            Some(program) => {
                let paragraph = program.paragraph.take();
                let before = if section {
                    program.section.take()
                } else {
                    None
                };
                (
                    program.section.or(Some(program.symbol)),
                    [paragraph, before],
                )
            }
            None => (self.open_section.filter(|_| !section), {
                let paragraph = self.open_paragraph.take();
                let before = if section {
                    self.open_section.take()
                } else {
                    None
                };
                [paragraph, before]
            }),
        };
        for symbol in ended.into_iter().flatten() {
            let symbol = &mut self.facts.symbols[symbol as usize];
            symbol.end_line = line.saturating_sub(1).max(symbol.line);
        }
        let end = at + 1 + usize::from(section);
        let symbol = self.declare(SymKind::Fn, at, parent, at..end);
        self.facts.symbols[symbol as usize].end_line = self.last;
        match (self.programs.last_mut(), section) {
            (Some(program), true) => program.section = Some(symbol),
            (Some(program), false) => program.paragraph = Some(symbol),
            (None, true) => self.open_section = Some(symbol),
            (None, false) => self.open_paragraph = Some(symbol),
        }
    }

    fn statement(&mut self, at: usize, end: usize) {
        let words = self.words;
        let verb = words.up(at).to_owned();
        let mut from = at + 1;
        match verb.as_str() {
            "EXIT" => return,
            "PERFORM" => from = self.perform(from, end),
            "GO" => {
                from += usize::from(words.up(from) == "TO");
                while from < end && words.is(from, Kind::Word) && words.up(from) != "DEPENDING" {
                    from = self.jump(from);
                }
            }
            "ALTER" => {
                while from < end && words.is(from, Kind::Word) {
                    from = self.jump(from);
                    while matches!(words.up(from), "TO" | "PROCEED") {
                        from += 1;
                    }
                }
            }
            "SORT" | "MERGE" => {
                for index in from..end {
                    if words.up(index) == "PROCEDURE"
                        && matches!(words.up(index - 1), "INPUT" | "OUTPUT")
                    {
                        self.perform(index + 1 + usize::from(words.up(index + 1) == "IS"), end);
                    }
                }
            }
            "CALL" | "CANCEL" if from < end => {
                self.call("call", from);
                from += usize::from(words.is(from, Kind::Text));
            }
            "ENTRY" if words.is(from, Kind::Text) => {
                let parent = self.programs.last().map(|program| program.symbol);
                let symbol = self.declare(SymKind::Fn, from, parent, at..end);
                self.facts.symbols[symbol as usize].end_line = words.line(from);
            }
            "SET" => {
                for index in from..end {
                    if words.up(index) == "ENTRY" && words.is(index + 1, Kind::Text) {
                        self.call("call", index + 1);
                    }
                }
            }
            _ => {}
        }
        self.operands(&verb, from, end);
    }

    /// A program that a literal or a variable names.
    fn call(&mut self, form: &str, at: usize) {
        let words = self.words;
        let line = words.line(at);
        let scope = self.scope();
        if let Some(name) = words.literal(at) {
            self.push(named_kind(form), form, name.trim(), line, scope);
        } else if words.is_name(at) {
            let variable = words.up(at).to_owned();
            let (qualifiers, _) = self.qualifiers(at);
            match self.programs.last_mut() {
                Some(program) => {
                    let call = (form.to_owned(), variable, qualifiers, line, scope);
                    program.calls.push(call);
                }
                None => self.push(
                    named_kind(form),
                    &format!("{form}variable{qualifiers}"),
                    &variable,
                    line,
                    scope,
                ),
            }
        }
    }

    /// One paragraph that a statement goes to; returns the index behind it.
    fn jump(&mut self, at: usize) -> usize {
        let words = self.words;
        let (qualifiers, behind) = self.qualifiers(at);
        let scope = self.scope();
        self.push(
            RefKind::Call,
            &format!("label{qualifiers}"),
            words.up(at),
            words.line(at),
            scope,
        );
        behind
    }

    /// `PERFORM A OF S THRU B 3 TIMES`; an inline PERFORM names no paragraph.
    fn perform(&mut self, at: usize, end: usize) -> usize {
        let words = self.words;
        if at >= end
            || !words.is(at, Kind::Word)
            || matches!(
                words.up(at),
                "UNTIL" | "VARYING" | "WITH" | "TEST" | "FOREVER" | "FUNCTION"
            )
        {
            return at;
        }
        let (qualifiers, behind) = self.qualifiers(at);
        if behind < end && (words.up(behind) == "TIMES" || words.up(behind) == "(") {
            return at;
        }
        let scope = self.scope();
        let line = words.line(at);
        let name = words.up(at);
        if behind + 1 < end && matches!(words.up(behind), "THRU" | "THROUGH") {
            let (last_qualifiers, last) = self.qualifiers(behind + 1);
            let stop = words.up(behind + 1);
            self.push(
                RefKind::Call,
                &format!("range{qualifiers}\t{stop}{last_qualifiers}"),
                name,
                line,
                scope,
            );
            return last;
        }
        self.push(
            RefKind::Call,
            &format!("label{qualifiers}"),
            name,
            line,
            scope,
        );
        behind
    }

    fn operands(&mut self, verb: &str, from: usize, end: usize) {
        let words = self.words;
        let has = |word: &str| (from..end).any(|at| words.up(at) == word);
        let giving = has("GIVING");
        let mut role = match verb {
            "COMPUTE" | "INITIALIZE" | "ACCEPT" | "WRITE" | "REWRITE" | "RELEASE" | "ALLOCATE"
            | "FREE" => Access::Write,
            "SET" if has("UP") || has("DOWN") => Access::Update,
            "SET" => Access::Write,
            "INSPECT" if has("REPLACING") || has("CONVERTING") => Access::Update,
            "XML" | "JSON" if words.up(from) == "GENERATE" => Access::Write,
            _ => Access::Read,
        };
        let mut depth = 0_usize;
        let mut at = from;
        while at < end {
            let word = words.up(at);
            if words.is(at, Kind::Sign) {
                match word {
                    "(" => depth += 1,
                    ")" => depth = depth.saturating_sub(1),
                    "=" if verb == "COMPUTE" && depth == 0 => role = Access::Read,
                    _ => {}
                }
                at += 1;
                continue;
            }
            if !words.is(at, Kind::Word) {
                at += 1;
                continue;
            }
            let own = self
                .programs
                .last()
                .is_some_and(|program| program.names.contains_key(word));
            let reserved = !own && is_reserved(word);
            if depth == 0 && reserved {
                role = next_role(verb, word, words.up(at - 1), role, giving);
            }
            match word {
                // The length of a field is read, whatever happens to the field.
                "LENGTH" if words.up(at + 1) == "OF" => {
                    at = self.operand(at + 2, Access::Read, None);
                    continue;
                }
                "ADDRESS" | "POINTER" if words.up(at + 1) == "OF" => {
                    // `SET ADDRESS OF ROW TO P` moves the item, an address read is no value.
                    at = if role == Access::Write && depth == 0 {
                        self.operand(at + 2, Access::Write, None)
                    } else {
                        at + 3
                    };
                    continue;
                }
                "DFHRESP" | "DFHVALUE" if words.up(at + 1) == "(" => {
                    at += 4;
                    continue;
                }
                "FUNCTION" => {
                    let name = words.up(at + 1);
                    if self
                        .programs
                        .last()
                        .is_some_and(|program| program.functions.contains(name))
                    {
                        let scope = self.scope();
                        self.push(RefKind::Call, "call", name, words.line(at + 1), scope);
                    }
                    at += 2;
                    continue;
                }
                _ => {}
            }
            if reserved || !words.is_name(at) {
                at += 1;
                continue;
            }
            let access = if depth > 0 { Access::Read } else { role };
            let stored = (verb == "MOVE" && access == Access::Write).then(|| self.source(from));
            at = self.operand(at, access, stored);
        }
    }

    /// What a MOVE stores.
    fn source(&self, at: usize) -> Stored {
        let words = self.words;
        if let Some(name) = words.literal(at) {
            return Stored::Literal(name);
        }
        match words.up(at) {
            "SPACE" | "SPACES" | "LOW-VALUE" | "LOW-VALUES" => Stored::Empty,
            word if words.is_name(at) && !is_reserved(word) => Stored::Variable(word.to_owned()),
            _ => Stored::Unknown,
        }
    }

    /// `EXEC CICS .. END-EXEC`, `EXEC SQL .. END-EXEC`; returns the index behind it.
    pub(super) fn block(&mut self, at: usize) -> usize {
        let words = self.words;
        let end = (at..words.count())
            .find(|&at| words.up(at) == "END-EXEC")
            .unwrap_or(words.count());
        match words.up(at + 1) {
            "SQL" => self.sql(at + 2, end),
            "CICS" | "DLI" => self.cics(at + 1, end),
            _ => {}
        }
        end + 1
    }

    fn sql(&mut self, from: usize, end: usize) {
        let words = self.words;
        let verb = words.up(from).to_owned();
        let scope = self.scope();
        match verb.as_str() {
            "INCLUDE" => {
                let name = words.stated(from + 1);
                if name.eq_ignore_ascii_case("SQLCA") || name.eq_ignore_ascii_case("SQLDA") {
                    return;
                }
                self.include(&name, words.line(from + 1), scope, "");
                return;
            }
            "DECLARE" if (from..end).any(|at| words.up(at) == "CURSOR") => {
                let parent = self.programs.last().map(|program| program.symbol);
                self.declare(SymKind::Var, from + 1, parent, from..end);
            }
            "DECLARE" => {
                // `DECLARE SHOP.ORDERS TABLE (..)`
                let table = (from + 1..end.min(from + 6)).find(|&at| words.up(at) == "TABLE");
                if let Some(table) = table.filter(|&table| table > from + 1) {
                    let parent = self.programs.last().map(|program| program.symbol);
                    self.declare(SymKind::Table, table - 1, parent, from..end);
                }
                return;
            }
            "OPEN" | "FETCH" | "CLOSE" => {
                let name = (from + 1..end).find(|&at| {
                    !matches!(words.up(at), "NEXT" | "PRIOR" | "FIRST" | "LAST" | "FROM")
                });
                if let Some(name) = name.filter(|&name| words.is_name(name)) {
                    self.push(
                        RefKind::Value,
                        "data",
                        words.up(name),
                        words.line(name),
                        scope,
                    );
                }
            }
            "WHENEVER" => {
                let target =
                    (from..end).find(|&at| matches!(words.up(at), "GOTO" | "TO" | "PERFORM"));
                if let Some(target) = target {
                    let name = target + 1 + usize::from(words.up(target + 1) == ":");
                    if words.is_name(name) {
                        self.jump(name);
                    }
                }
                return;
            }
            _ => {}
        }
        let mut role = Access::Read;
        let mut nested: Vec<bool> = Vec::new();
        let mut at = from;
        while at < end {
            let word = words.up(at);
            match word {
                "INTO" if matches!(verb.as_str(), "SELECT" | "FETCH") => role = Access::Write,
                "FROM" | "WHERE" | "USING" | "VALUES" | "SET" => role = Access::Read,
                // `:WS-ROW`, `:DCLORDERS.ID`
                ":" if words.is_name(at + 1) => {
                    let mut name = at + 1;
                    let mut form = "data".to_owned();
                    if words.is(at + 2, Kind::Period) && words.is_name(at + 3) {
                        form = format!("data.{}", words.up(name));
                        name = at + 3;
                    }
                    let known = words.up(name).to_owned();
                    self.push(role.kind(), &form, &known, words.line(name), scope);
                    if role == Access::Write
                        && let Some(program) = self.programs.last_mut()
                    {
                        program.stores.push((known, String::new(), Stored::Unknown));
                    }
                    at = name;
                }
                _ => {}
            }
            match word {
                "(" => nested.push(words.up(at + 1) == "SELECT"),
                ")" => {
                    nested.pop();
                }
                _ => {}
            }
            // `EXTRACT(YEAR FROM DAY)` names no table.
            let clause = nested.last().is_none_or(|select| *select);
            let writes = matches!(
                (word, verb.as_str()),
                ("INTO", "INSERT") | ("FROM", "DELETE")
            ) || word == "UPDATE" && at == from;
            let reads =
                matches!(word, "FROM" | "JOIN") && !matches!(verb.as_str(), "FETCH" | "DELETE");
            if clause && (writes || reads) {
                at = self.table(at + 1, end, writes);
                continue;
            }
            at += 1;
        }
    }

    /// `SHOP.ORDERS O, SHOP.ROWS`: tables of one clause.
    fn table(&mut self, mut at: usize, end: usize, writes: bool) -> usize {
        let words = self.words;
        while at < end && words.is_name(at) && !is_sql(words.up(at)) {
            let mut schema = "";
            while words.is(at + 1, Kind::Period) && words.is_name(at + 2) {
                schema = words.up(at);
                at += 2;
            }
            let scope = self.scope();
            self.facts.refs.push(Ref {
                kind: RefKind::Query,
                name: words.up(at).into(),
                qualifier: facts::TableName {
                    access: if writes {
                        facts::TableAccess::Write
                    } else {
                        facts::TableAccess::Read
                    },
                    sure: true,
                    schema,
                    stated: !schema.is_empty(),
                }
                .encode()
                .map(Into::into),
                scope,
                line: words.line(at),
                arity: NO_ARITY,
                byte: NO_BYTE,
            });
            // `ORDERS AS O, CUSTOMERS`
            at += 1;
            while at < end && words.is_name(at) && !is_sql(words.up(at)) {
                at += 1;
            }
            if words.up(at) != "," {
                break;
            }
            at += 1;
        }
        at
    }

    fn cics(&mut self, from: usize, end: usize) {
        let words = self.words;
        let cics = words.up(from) == "CICS";
        let mut options: Vec<(&str, Range<usize>)> = Vec::new();
        let mut plain: Vec<&str> = Vec::new();
        let mut at = from + 1;
        while at < end {
            if words.up(at + 1) == "(" && words.is(at, Kind::Word) {
                let mut depth = 0_usize;
                let mut close = at + 1;
                while close < end {
                    match words.up(close) {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    close += 1;
                }
                options.push((words.up(at), at + 2..close));
                at = close + 1;
            } else {
                plain.push(words.up(at));
                at += 1;
            }
        }
        let verb = plain.first().copied().unwrap_or(words.up(from + 1));
        let handle = verb == "HANDLE";
        for (key, value) in &options {
            let first = value.start;
            if !cics || value.is_empty() {
                continue;
            }
            let form = match *key {
                "PROGRAM" if matches!(verb, "LINK" | "XCTL" | "LOAD" | "HANDLE" | "RELEASE") => {
                    "call"
                }
                "TRANSID" if matches!(verb, "RETURN" | "START") => "transaction",
                "MAP" if matches!(verb, "SEND" | "RECEIVE") => "map",
                "MAPSET" if matches!(verb, "SEND" | "RECEIVE") => "mapset",
                "FILE" | "DATASET" => "cicsfile",
                // `HANDLE CONDITION NOTFND(PARA)`
                _ if handle
                    && words.is_name(first)
                    && (*key == "LABEL" || !plain.contains(&"ABEND")) =>
                {
                    self.jump(first);
                    continue;
                }
                _ => continue,
            };
            self.call(form, first);
        }
        if handle && !plain.contains(&"ABEND") {
            return;
        }
        for (key, value) in options {
            if key == "LABEL" {
                continue;
            }
            let writes = GIVEN_BACK.contains(&key)
                || matches!(verb, "ASKTIME" | "ASSIGN")
                || verb == "INQUIRE" && key != "PROGRAM"
                || verb == "FORMATTIME" && !matches!(key, "ABSTIME" | "DATESEP" | "TIMESEP");
            let updates = key == "LENGTH"
                && matches!(
                    verb,
                    "RECEIVE" | "READ" | "READNEXT" | "READPREV" | "RETRIEVE" | "READQ"
                )
                || key == "RIDFLD" && matches!(verb, "READNEXT" | "READPREV");
            let role = match (updates, writes) {
                (true, _) => Access::Update,
                (_, true) => Access::Write,
                _ => Access::Read,
            };
            let mut depth = 0_usize;
            let mut at = value.start;
            while at < value.end {
                match words.up(at) {
                    "(" => depth += 1,
                    ")" => depth = depth.saturating_sub(1),
                    "DFHRESP" | "DFHVALUE" => break,
                    "LENGTH" if words.up(at + 1) == "OF" => {
                        at = self.operand(at + 2, Access::Read, None);
                        continue;
                    }
                    _ => {
                        let access = if depth > 0 { Access::Read } else { role };
                        at = self.operand(at, access, None);
                        continue;
                    }
                }
                at += 1;
            }
        }
    }
}

/// A program is called, a map, a file or a transaction used.
pub(super) fn named_kind(form: &str) -> RefKind {
    if form.starts_with("call") {
        RefKind::Call
    } else {
        RefKind::Value
    }
}

fn is_sql(word: &str) -> bool {
    matches!(
        word,
        "WHERE"
            | "SET"
            | "ORDER"
            | "GROUP"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "ON"
            | "FOR"
            | "WITH"
            | "VALUES"
            | "UNION"
            | "FETCH"
            | "SELECT"
            | "HAVING"
    )
}

/// What the operands behind a word of a statement are.
fn next_role(verb: &str, word: &str, before: &str, role: Access, giving: bool) -> Access {
    use Access::{Read, Update, Write};
    match (verb, word) {
        ("MOVE", "TO") | ("ADD" | "SUBTRACT" | "MULTIPLY" | "DIVIDE", "GIVING") => Write,
        ("ADD", "TO") | ("SUBTRACT", "FROM") | ("MULTIPLY", "BY") | ("DIVIDE", "INTO") => {
            if giving { Read } else { Update }
        }
        ("DIVIDE", "BY") => Read,
        ("DIVIDE", "REMAINDER") => Write,
        ("COMPUTE", "EQUAL") | ("SET", "TO" | "BY") | ("INITIALIZE", "REPLACING" | "TO") => Read,
        ("ACCEPT", "FROM" | "LINE" | "COLUMN" | "AT" | "WITH") => Read,
        ("STRING", "INTO") | ("UNSTRING", "INTO" | "DELIMITER" | "COUNT") => Write,
        ("STRING" | "UNSTRING", "POINTER") | ("UNSTRING" | "INSPECT", "TALLYING") => Update,
        ("INSPECT", "FOR" | "REPLACING" | "CONVERTING" | "TO") => Read,
        ("READ" | "RETURN", "INTO") => Write,
        ("READ", "KEY") => Read,
        ("WRITE", "FROM" | "ADVANCING" | "AFTER" | "BEFORE") | ("REWRITE" | "RELEASE", "FROM") => {
            Read
        }
        ("PERFORM", "VARYING") | ("SEARCH", "VARYING") => Write,
        ("PERFORM", "AFTER") if before != "TEST" => Write,
        ("PERFORM", "FROM" | "UNTIL" | "BY") | ("SEARCH", "AT") => Read,
        ("CALL", "USING" | "REFERENCE") => Update,
        ("CALL", "VALUE" | "CONTENT") => Read,
        ("CALL", "RETURNING" | "GIVING") | ("ALLOCATE", "RETURNING") => Write,
        ("XML" | "JSON", "FROM") => Read,
        ("XML" | "JSON", "COUNT") | ("JSON", "INTO") => Write,
        _ => role,
    }
}
