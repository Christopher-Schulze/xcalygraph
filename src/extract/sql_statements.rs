//! What SQL statements define and which tables, views and routines they name. The reader follows
//! clauses, brackets and `WITH` names, not a grammar, so it takes every dialect.

use super::sql_tokens::{BATCH_END, Kind, Token, Tokens};
use crate::domain::facts::SymKind;

/// Rows of a bulk insert say nothing new after this many tokens.
const MAX_TOKENS: usize = 100_000;
/// `UPDATE a JOIN b ON .. SET`: tokens until SET; prose has none.
const SET_WITHIN: usize = 200;
/// Brackets inside brackets, and texts inside texts.
const DEPTH: usize = 100;
const TEXTS: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Mode {
    Read,
    Write,
    /// A definition points to it: foreign key, trigger, index, comment.
    Names,
    Calls,
    Drops,
}

#[derive(Clone, Debug)]
pub(super) struct Use {
    pub schema: String,
    pub name: String,
    pub line: u32,
    /// Byte behind the name.
    pub end: usize,
    pub mode: Mode,
    /// False inside a text that is run as SQL.
    pub sure: bool,
}

#[derive(Debug)]
pub(super) struct Object {
    pub kind: SymKind,
    pub schema: String,
    pub name: String,
    pub columns: (Vec<String>, Vec<String>),
}

pub(super) struct Statement {
    pub object: Option<Object>,
    pub uses: Vec<Use>,
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub end_line: u32,
    /// `SET search_path = shop`: the schema of the names from here on.
    pub search_path: Option<String>,
}

/// Words between CREATE and the kind of the object.
const MODIFIERS: &[&str] = &[
    "or",
    "replace",
    "alter",
    "global",
    "local",
    "temp",
    "temporary",
    "unlogged",
    "materialized",
    "recursive",
    "constraint",
    "unique",
    "external",
    "foreign",
    "virtual",
    "editionable",
    "noneditionable",
    "force",
    "algorithm",
    "merge",
    "undefined",
    "temptable",
    "sql",
    "security",
    "invoker",
    "definer",
    "clustered",
    "nonclustered",
    "fulltext",
    "spatial",
    "bitmap",
    "aggregate",
    "transient",
    "volatile",
    "dynamic",
    "secure",
    "live",
    "if",
    "not",
    "exists",
];

const KINDS: &[&str] = &[
    "table",
    "view",
    "function",
    "procedure",
    "proc",
    "trigger",
    "event",
    "index",
    "type",
    "domain",
    "policy",
    "rule",
];

/// The kind of the object behind CREATE or ALTER; nothing for what no relation needs.
fn kind_at(tokens: &[Token], from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(token) = tokens.get(at) {
        if KINDS.iter().any(|kind| token.is(kind)) {
            // `CREATE TABLE FUNCTION` of BigQuery
            let function = tokens.get(at + 1).is_some_and(|next| next.is("function"));
            return Some(if function { at + 1 } else { at });
        }
        // DEFINER = `root`@`localhost`
        if token.is("definer") && tokens.get(at + 1).is_some_and(|next| next.sign("=")) {
            at += 3;
            if tokens
                .get(at)
                .is_some_and(|next| next.sign("@") || next.sign("("))
            {
                at += 2;
            }
        } else if token.sign("=") || MODIFIERS.iter().any(|word| token.is(word)) {
            at += 1;
        } else {
            return None;
        }
    }
    None
}

/// Words that start a statement of their own where a semicolon is missing.
const STARTS: [&str; 9] = [
    "create", "insert", "alter", "drop", "update", "delete", "truncate", "exec", "merge",
];

/// Reads all statements of a text that starts at `line`.
pub(super) fn read(text: &str, line: u32, escaped: bool, mut take: impl FnMut(Statement)) {
    let mut tokens: Vec<Token> = Vec::new();
    // Open brackets and blocks; whether a block can follow, and whether Oracle declares first.
    let (mut brackets, mut blocks) = (0i32, 0i32);
    let (mut routine, mut declares) = (None::<bool>, false);
    for token in Tokens::new(text, line, escaped) {
        let before = tokens.last().copied();
        let ends = token.sign(BATCH_END) || token.sign(";") && blocks <= 0 && !declares;
        // `CREATE TABLE a (..)` and `SET NOCOUNT ON` can end with their line.
        let starts = !ends
            && brackets <= 0
            && before.is_some_and(|before| before.line < token.line)
            && STARTS.iter().any(|word| token.is(word))
            && match tokens.first() {
                Some(first) if first.is("create") => {
                    before.is_some_and(|before| before.sign(")"))
                        && kind_at(&tokens, 1)
                            .is_some_and(|at| tokens[at].is("table") || tokens[at].is("index"))
                }
                Some(first) => {
                    ["set", "use", "prompt", "print"]
                        .iter()
                        .any(|word| first.is(word))
                        || token.is("create") && !first.is("explain")
                }
                None => false,
            };
        if ends || starts {
            finish(&tokens, &mut take);
            tokens.clear();
            (brackets, blocks) = (0, 0);
            (routine, declares) = (None, false);
            if ends {
                continue;
            }
        }
        if token.sign("(") {
            brackets += 1;
        } else if token.sign(")") {
            brackets -= 1;
        } else if token.kind == Kind::Word && brackets <= 0 && !tokens.is_empty() {
            let word = |words: &[&str]| words.iter().any(|word| token.is(word));
            let after = |words: &[&str]| {
                before.is_some_and(|before| words.iter().any(|word| before.is(word)))
            };
            let watched = word(&[
                "begin",
                "case",
                "end",
                "if",
                "loop",
                "while",
                "repeat",
                "for",
                "is",
                "tran",
                "transaction",
                "work",
            ]);
            if watched
                && *routine.get_or_insert_with(|| {
                    tokens[0].is("create")
                        && kind_at(&tokens, 1).is_some_and(|at| {
                            ["function", "procedure", "proc", "trigger", "event"]
                                .iter()
                                .any(|kind| tokens[at].is(kind))
                        })
                })
            {
                let closed = after(&["end"]);
                if word(&["begin", "case"]) && !closed
                    || word(&["if", "loop", "while", "repeat", "for"]) && closed
                {
                    blocks += 1;
                    declares &= !word(&["begin"]);
                } else if word(&["end"])
                    || word(&["tran", "transaction", "work"]) && after(&["begin"])
                {
                    blocks -= 1;
                } else if word(&["is"]) && blocks <= 0 {
                    declares = true;
                }
            }
        }
        if tokens.len() < MAX_TOKENS {
            tokens.push(token);
        }
    }
    finish(&tokens, &mut take);
}

fn finish(tokens: &[Token], take: &mut impl FnMut(Statement)) {
    let (Some(first), Some(last)) = (tokens.first(), tokens.last()) else {
        return;
    };
    let mut reader = Reader::new(tokens, true, 0);
    reader.statement(0, tokens.len());
    take(Statement {
        object: reader.object,
        uses: reader.uses,
        start: first.start,
        end: last.end,
        line: first.line,
        end_line: last.line + last.text.matches('\n').count() as u32,
        search_path: reader.search_path,
    });
}

struct Reader<'s, 't> {
    tokens: &'s [Token<'t>],
    /// The closing bracket per opening one.
    closes: Vec<usize>,
    /// Names that `WITH` binds here.
    bound: Vec<String>,
    /// Names for the tables of this level, with their use.
    aliases: Vec<(String, usize)>,
    uses: Vec<Use>,
    object: Option<Object>,
    search_path: Option<String>,
    sure: bool,
    texts: usize,
    depth: usize,
}

/// A name with its schema, and the place behind it.
struct Named {
    schema: String,
    name: String,
    line: u32,
    end: usize,
    quoted: bool,
    next: usize,
}

/// Words in front of a bracket that call nothing.
const NO_CALLS: &[&str] = &[
    "add",
    "all",
    "and",
    "any",
    "array",
    "as",
    "between",
    "bigint",
    "binary",
    "bit",
    "blob",
    "by",
    "cascade",
    "case",
    "cast",
    "change",
    "char",
    "character",
    "charset",
    "check",
    "clustered",
    "coalesce",
    "collate",
    "column",
    "comment",
    "conflict",
    "constraint",
    "count",
    "database",
    "date",
    "datetime",
    "datetime2",
    "decimal",
    "default",
    "distinct",
    "div",
    "double",
    "drop",
    "else",
    "end",
    "engine",
    "enum",
    "except",
    "exclude",
    "exists",
    "extract",
    "filter",
    "float",
    "for",
    "format",
    "from",
    "generated",
    "greatest",
    "group",
    "having",
    "identity",
    "if",
    "in",
    "include",
    "index",
    "inherits",
    "int",
    "integer",
    "intersect",
    "interval",
    "into",
    "is",
    "join",
    "key",
    "lateral",
    "least",
    "like",
    "limit",
    "max",
    "min",
    "mod",
    "modify",
    "nchar",
    "nonclustered",
    "not",
    "now",
    "nullif",
    "number",
    "numeric",
    "nvarchar",
    "offset",
    "on",
    "options",
    "or",
    "order",
    "over",
    "overlay",
    "partition",
    "position",
    "primary",
    "range",
    "real",
    "recursive",
    "references",
    "regexp",
    "returning",
    "returns",
    "row",
    "rows",
    "select",
    "separator",
    "set",
    "smallint",
    "some",
    "storing",
    "substring",
    "sum",
    "table",
    "text",
    "then",
    "time",
    "timestamp",
    "timestamptz",
    "tinyint",
    "to",
    "trim",
    "union",
    "unique",
    "unnest",
    "using",
    "values",
    "varbinary",
    "varchar",
    "varchar2",
    "when",
    "where",
    "window",
    "with",
    "within",
    "insert",
    "update",
    "delete",
    "merge",
    "create",
    "alter",
];

/// Functions that take `FROM` between their arguments.
const FROM_INSIDE: [&str; 5] = ["extract", "substring", "trim", "overlay", "position"];

/// Words that end the list of tables behind `FROM`.
const AFTER_TABLES: [&str; 20] = [
    "where",
    "group",
    "order",
    "having",
    "limit",
    "union",
    "intersect",
    "except",
    "minus",
    "set",
    "returning",
    "window",
    "qualify",
    "when",
    "offset",
    "fetch",
    "for",
    "select",
    "values",
    "connect",
];

/// Further words that end a list of tables; each can be the name of a table as well.
const ENDS_LIST: [&str; 14] = [
    "into",
    "distribute",
    "cluster",
    "sort",
    "duplicate",
    "raise",
    "loop",
    "then",
    "do",
    "view",
    "prewhere",
    "settings",
    "partition",
    "pivot",
];

/// Words behind a table that are no other name for it.
const NO_ALIAS: [&str; 22] = [
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "join",
    "on",
    "using",
    "straight_join",
    "tablesample",
    "with",
    "as",
    "outer",
    "force",
    "use",
    "ignore",
    "lateral",
    "apply",
    "into",
    "do",
    "duplicate",
];

/// Words behind INSERT that are no table: events and options.
const NO_INSERT: [&str; 13] = [
    "into",
    "overwrite",
    "ignore",
    "low_priority",
    "high_priority",
    "delayed",
    "on",
    "or",
    "all",
    "first",
    "of",
    "and",
    "top",
];

/// `UPDATE` behind these words is an event or a lock.
const NO_UPDATE: [&str; 9] = [
    "for", "key", "do", "on", "or", "before", "after", "of", "grant",
];

/// Languages of routines that are no SQL.
const FOREIGN: [&str; 12] = [
    "c",
    "internal",
    "plpython3u",
    "plpythonu",
    "plpython2u",
    "plperl",
    "plperlu",
    "plv8",
    "javascript",
    "js",
    "python",
    "java",
];

impl<'s, 't> Reader<'s, 't> {
    fn new(tokens: &'s [Token<'t>], sure: bool, texts: usize) -> Self {
        let mut closes = vec![0; tokens.len()];
        let mut open = Vec::new();
        for (at, token) in tokens.iter().enumerate() {
            if token.sign("(") {
                open.push(at);
            } else if token.sign(")")
                && let Some(start) = open.pop()
            {
                closes[start] = at;
            }
        }
        // A bracket without an end reaches to the end of the statement.
        for start in open {
            closes[start] = tokens.len();
        }
        Self {
            tokens,
            closes,
            bound: Vec::new(),
            aliases: Vec::new(),
            uses: Vec::new(),
            object: None,
            search_path: None,
            sure,
            texts,
            depth: 0,
        }
    }

    fn word(&self, at: usize, word: &str) -> bool {
        self.tokens.get(at).is_some_and(|token| token.is(word))
    }

    fn one_of(&self, at: usize, words: &[&str]) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| words.iter().any(|word| token.is(word)))
    }

    fn sign(&self, at: usize, sign: &str) -> bool {
        self.tokens.get(at).is_some_and(|token| token.sign(sign))
    }

    fn skip(&self, mut at: usize, words: &[&str]) -> usize {
        while self.one_of(at, words) {
            at += 1;
        }
        at
    }

    fn find(&self, from: usize, to: usize, word: &str) -> Option<usize> {
        (from..to).find(|&at| self.word(at, word))
    }

    /// `shop.orders`, `"My Table"`. Nothing if the rest of the name is filled in at run time.
    fn name(&self, at: usize) -> Option<Named> {
        let first = self.tokens.get(at).filter(|token| token.is_name())?;
        let (mut last, mut schema, mut next) = (first, "", at + 1);
        // `project.shop.orders` in one pair of quotes
        if first.kind == Kind::Quoted
            && !self.sign(next, ".")
            && !first.text.contains(' ')
            && let Some((before, name)) = first.text.rsplit_once('.')
            && !name.is_empty()
        {
            return Some(Named {
                schema: before.rsplit('.').next().unwrap_or(before).to_owned(),
                name: name.to_owned(),
                line: first.line,
                end: first.end,
                quoted: true,
                next,
            });
        }
        while self.sign(next, ".")
            && let Some(part) = self.tokens.get(next + 1).filter(|token| token.is_name())
        {
            schema = last.text;
            last = part;
            next += 2;
        }
        let open = self.tokens.get(next).is_some_and(|token| {
            token.start == last.end
                && token.kind == Kind::Sign
                && matches!(token.text, "%" | "{" | "$" | "#" | "@" | "." | "?" | "-")
        });
        (!open).then(|| Named {
            schema: schema.to_owned(),
            name: last.text.to_owned(),
            line: last.line,
            end: last.end,
            quoted: last.kind == Kind::Quoted,
            next,
        })
    }

    fn add(&mut self, named: Named, mode: Mode) {
        let bound = named.schema.is_empty()
            && mode != Mode::Calls
            && self
                .bound
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&named.name));
        let starts = named
            .name
            .starts_with(|ch: char| ch.is_alphabetic() || ch == '_' || named.quoted);
        if !bound && starts {
            self.uses.push(Use {
                schema: named.schema,
                name: named.name,
                line: named.line,
                end: named.end,
                mode,
                sure: self.sure,
            });
        }
    }

    /// Adds the name at a place and returns the place behind it.
    fn uses_at(&mut self, at: usize, mode: Mode) -> usize {
        match self.name(at) {
            Some(named) => {
                let next = named.next;
                self.add(named, mode);
                next
            }
            None => at + 1,
        }
    }

    /// `a, ONLY b, c`
    fn names(&mut self, mut at: usize, to: usize, mode: Mode) -> usize {
        loop {
            at = self.skip(at, &["only", "if", "exists"]);
            at = self.uses_at(at, mode);
            if at >= to || !self.sign(at, ",") {
                return at;
            }
            at += 1;
        }
    }

    fn statement(&mut self, from: usize, to: usize) {
        if self.depth < DEPTH {
            self.depth += 1;
            self.read_statement(from, to);
            self.depth -= 1;
        }
    }

    fn read_statement(&mut self, from: usize, to: usize) {
        let from = self.skip(
            from,
            &["begin", "atomic", "loop", "else", "explain", "analyze"],
        );
        let Some(first) = self.tokens.get(from).filter(|_| from < to) else {
            return;
        };
        let word = if first.kind == Kind::Word {
            first.text.to_ascii_lowercase()
        } else {
            String::new()
        };
        match word.as_str() {
            "create" => self.create(from + 1, to),
            "alter" | "drop" => {
                let at = self.skip(from + 1, &["materialized", "foreign"]);
                if !self.one_of(at, &["table", "view"]) {
                    return;
                }
                if word == "drop" {
                    self.names(at + 1, to, Mode::Drops);
                    return;
                }
                let at = self.skip(at + 1, &["if", "exists", "only"]);
                let at = self.uses_at(at, Mode::Write);
                for place in at..to {
                    if self.word(place, "inherit")
                        || self.word(place, "partition") && self.word(place - 1, "attach")
                    {
                        self.uses_at(place + 1, Mode::Names);
                    }
                }
                self.level(at, to, false);
            }
            "truncate" => {
                let at = self.skip(from + 1, &["table"]);
                self.names(at, to, Mode::Write);
            }
            "refresh" => {
                let at = self.skip(from + 1, &["materialized", "view", "concurrently"]);
                self.uses_at(at, Mode::Write);
            }
            "comment" => {
                let at = self.skip(from + 1, &["on", "materialized"]);
                if self.one_of(at, &["table", "view"]) {
                    self.uses_at(at + 1, Mode::Names);
                }
            }
            "copy" => {
                if self.sign(from + 1, "(") {
                    self.level(from + 2, self.closes[from + 1], false);
                } else {
                    let out = self.find(from, to, "to").is_some()
                        && self.find(from, to, "from").is_none();
                    self.uses_at(from + 1, if out { Mode::Read } else { Mode::Write });
                }
            }
            "set" => {
                let at = self.skip(from + 1, &["local", "session"]);
                if self.word(at, "search_path") {
                    self.search_path = self.tokens[at + 1..to]
                        .iter()
                        .filter(|token| {
                            matches!(token.kind, Kind::Word | Kind::Quoted | Kind::Text)
                        })
                        .map(|token| token.text)
                        .find(|text| !matches!(*text, "to" | "TO" | "$user" | "\"$user\""))
                        .map(str::to_owned);
                } else {
                    self.level(from + 1, to, false);
                }
            }
            "call" | "exec" => {
                let at = self.uses_at(from + 1, Mode::Calls);
                self.level(at, to, false);
            }
            "do" => {
                let foreign = self.foreign(from, to);
                let body = self.tokens[from..to]
                    .iter()
                    .find(|token| matches!(token.kind, Kind::Body | Kind::Text));
                if let Some(&body) = body.filter(|_| !foreign) {
                    self.text(body, true);
                }
            }
            "grant" | "revoke" | "fetch" | "move" | "close" | "use" | "raise" | "import" => {}
            _ => self.level(from, to, false),
        }
    }

    /// The statements between `;` inside a routine.
    fn block(&mut self, from: usize, to: usize) {
        let mut start = from;
        for at in from..to {
            if self.sign(at, ";") {
                self.statement(start, at);
                start = at + 1;
            }
        }
        self.statement(start, to);
    }

    /// A text that holds SQL.
    fn text(&mut self, token: Token, sure: bool) {
        if self.texts >= TEXTS {
            return;
        }
        let tokens: Vec<Token> = Tokens::new(token.text, token.line, false)
            .take(MAX_TOKENS)
            .collect();
        let mut reader = Reader::new(&tokens, self.sure && sure, self.texts + 1);
        reader.block(0, tokens.len());
        self.uses.append(&mut reader.uses);
    }

    fn create(&mut self, from: usize, to: usize) {
        let Some(at) = kind_at(&self.tokens[..to], from) else {
            return;
        };
        let kind = self.tokens[at].text.to_ascii_lowercase();
        let at = self.skip(at + 1, &["if", "not", "exists", "concurrently"]);
        match kind.as_str() {
            "index" => {
                // The name of the index may be missing.
                if let Some(on) = self.find(at, to, "on") {
                    let table = self.skip(on + 1, &["only"]);
                    self.uses_at(table, Mode::Names);
                }
                return;
            }
            "policy" | "rule" => {
                if let Some(on) = self.find(at, to, if kind == "rule" { "to" } else { "on" }) {
                    let next = self.uses_at(on + 1, Mode::Names);
                    self.level(next, to, false);
                }
                return;
            }
            _ => {}
        }
        let Some(named) = self.name(at) else { return };
        let next = named.next;
        let mut object = Object {
            kind: match kind.as_str() {
                "table" => SymKind::Table,
                "view" => SymKind::View,
                "domain" => SymKind::Alias,
                "type" if self.word(next, "as") && self.word(next + 1, "enum") => SymKind::Enum,
                "type" if self.word(next, "as") && self.sign(next + 1, "(") => SymKind::Struct,
                "type" => SymKind::Alias,
                _ => SymKind::Fn,
            },
            schema: named.schema,
            name: named.name,
            columns: (Vec::new(), Vec::new()),
        };
        match kind.as_str() {
            "table" => {
                if self.sign(next, "(") {
                    object.columns = self.columns(next + 1, self.closes[next]);
                }
                self.table(next, to);
            }
            "view" => {
                let body = if self.sign(next, "(") {
                    self.closes[next] + 1
                } else {
                    next
                };
                self.level(body, to, false);
            }
            "trigger" => self.trigger(next, to),
            "type" | "domain" => {}
            _ => self.routine(next, to),
        }
        self.object = Some(object);
    }

    fn table(&mut self, from: usize, to: usize) {
        for at in from..to {
            let after = self.tokens.get(at + 1);
            if self.word(at, "like")
                && (at == from || self.sign(at - 1, "(") || self.sign(at - 1, ","))
                || self.word(at, "of") && self.word(at.wrapping_sub(1), "partition")
            {
                self.uses_at(at + 1, Mode::Names);
            } else if self.word(at, "inherits") && after.is_some_and(|after| after.sign("(")) {
                self.names(at + 2, self.closes[at + 1], Mode::Names);
            }
        }
        self.level(from, to, false);
    }

    fn trigger(&mut self, from: usize, to: usize) {
        let Some(on) = self.find(from, to, "on") else {
            return;
        };
        let next = self.uses_at(on + 1, Mode::Names);
        let runs = self
            .find(next, to, "execute")
            .filter(|&at| self.one_of(at + 1, &["function", "procedure"]));
        match runs {
            Some(at) => {
                // `WHEN (..)` can hold a subselect.
                self.level(next, at, false);
                self.uses_at(at + 2, Mode::Calls);
            }
            None => self.block(next, to),
        }
    }

    /// `LANGUAGE plpython3u`: the body is no SQL.
    fn foreign(&self, from: usize, to: usize) -> bool {
        (from..to).any(|at| {
            self.word(at, "language")
                && self.tokens.get(at + 1).is_some_and(|name| {
                    FOREIGN
                        .iter()
                        .any(|foreign| name.text.eq_ignore_ascii_case(foreign))
                })
        })
    }

    fn routine(&mut self, from: usize, to: usize) {
        let from = if self.sign(from, "(") {
            self.closes[from] + 1
        } else {
            from
        };
        let foreign = self.foreign(from, to);
        if let Some(of) = self.find(from, to, "setof") {
            self.uses_at(of + 1, Mode::Names);
        }
        if foreign {
            return;
        }
        let body = (from..to).find(|&at| {
            let token = &self.tokens[at];
            token.kind == Kind::Body || token.kind == Kind::Text && self.word(at - 1, "as")
        });
        match body {
            Some(at) => self.text(self.tokens[at], true),
            None => {
                let start = (from..to).find(|&at| self.one_of(at, &["begin", "as", "return"]));
                self.block(start.unwrap_or(from), to);
            }
        }
    }

    /// Names and types of the columns of `CREATE TABLE`.
    fn columns(&self, from: usize, to: usize) -> (Vec<String>, Vec<String>) {
        let (mut names, mut types) = (Vec::new(), Vec::new());
        let mut at = from;
        while at < to {
            let constraint = self.one_of(
                at,
                &[
                    "constraint",
                    "primary",
                    "foreign",
                    "unique",
                    "check",
                    "key",
                    "index",
                    "exclude",
                    "like",
                    "fulltext",
                    "spatial",
                    "period",
                ],
            );
            if !constraint
                && let (Some(name), Some(first)) = (self.tokens.get(at), self.tokens.get(at + 1))
                && at + 1 < to
                && name.is_name()
                && first.is_name()
            {
                let mut end = at + 2;
                while self.sign(end, ".") && end + 1 < to {
                    end += 2;
                }
                if self.sign(end, "(") {
                    end = self.closes[end] + 1;
                }
                while self.sign(end, "[") || self.sign(end, "]") {
                    end += 1;
                }
                names.push(name.text.to_owned());
                types.push(
                    self.tokens[at + 1..end.min(to)]
                        .iter()
                        .map(|token| token.text)
                        .collect::<String>()
                        .to_ascii_lowercase(),
                );
            }
            while at < to && !self.sign(at, ",") {
                at = if self.sign(at, "(") {
                    self.closes[at] + 1
                } else {
                    at + 1
                };
            }
            at += 1;
        }
        (names, types)
    }

    /// `WITH a AS (..), b (x) AS NOT MATERIALIZED (..)`: binds the names and returns the place
    /// behind them.
    fn with(&mut self, at: usize) -> Option<usize> {
        let recursive = self.word(at + 1, "recursive");
        let mut at = if recursive { at + 2 } else { at + 1 };
        loop {
            let name = self.tokens.get(at).filter(|token| token.is_name())?;
            let name = name.text.to_owned();
            let mut body = at + 1;
            if self.sign(body, "(") {
                body = self.closes[body] + 1;
            }
            if !self.word(body, "as") {
                return None;
            }
            body = self.skip(body + 1, &["not", "materialized"]);
            if !self.sign(body, "(") {
                return None;
            }
            let close = self.closes[body];
            if recursive {
                self.bound.push(name.clone());
            }
            self.level(body + 1, close, false);
            // Without RECURSIVE a query of this name inside means the table.
            self.bound.push(name);
            at = close + 1;
            if !self.sign(at, ",") {
                return Some(at);
            }
            at += 1;
        }
    }

    /// One entry behind `FROM`, `JOIN` or a comma.
    fn item(&mut self, at: usize, mode: Mode) -> usize {
        let at = self.skip(at, &["only", "lateral"]);
        let at = if mode == Mode::Write {
            self.skip(at, &["table"])
        } else {
            at
        };
        if self.sign(at, "(") {
            let close = self.closes[at];
            let query = self.one_of(at + 1, &["select", "with", "values", "table"]);
            self.level(at + 1, close, !query);
            return close + 1;
        }
        let Some(named) = self.name(at) else {
            return at;
        };
        let next = named.next;
        if !named.quoted
            && named.schema.is_empty()
            && (["select", "values", "set", "dual"]
                .iter()
                .any(|word| named.name.eq_ignore_ascii_case(word))
                || AFTER_TABLES
                    .iter()
                    .any(|word| named.name.eq_ignore_ascii_case(word)))
        {
            return at;
        }
        if self.sign(next, "(") && mode == Mode::Read {
            self.call(named);
            self.level(next + 1, self.closes[next], false);
            return self.closes[next] + 1;
        }
        let known = self.uses.len();
        self.add(named, mode);
        if self.uses.len() > known {
            let alias = self.skip(next, &["as"]);
            if let Some(alias) = self.tokens.get(alias).filter(|token| {
                token.is_name()
                    && !AFTER_TABLES
                        .iter()
                        .chain(&NO_ALIAS)
                        .any(|word| token.is(word))
            }) {
                self.aliases.push((alias.text.to_owned(), known));
            }
        }
        next
    }

    /// `UPDATE u SET .. FROM users u` and `DELETE u FROM users u` change the table behind the name.
    fn targets(&mut self, targets: &[Named], first: usize, aliases: usize) {
        for target in targets {
            let aliased = self.aliases[aliases..]
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(&target.name))
                .map(|&(_, used)| used);
            if let Some(used) = aliased {
                let named = self.uses[first..]
                    .iter()
                    .position(|used| used.end == target.end);
                self.uses[used].mode = Mode::Write;
                if let Some(named) = named.filter(|named| first + named != used) {
                    self.uses.remove(first + named);
                    for (_, used) in &mut self.aliases[aliases..] {
                        *used -= usize::from(*used > first + named);
                    }
                }
            } else if let Some(used) = self.uses[first..]
                .iter_mut()
                .find(|used| used.name.eq_ignore_ascii_case(&target.name))
            {
                used.mode = Mode::Write;
            }
        }
    }

    fn call(&mut self, named: Named) {
        let plain = named.schema.is_empty() && !named.quoted;
        if !(plain
            && NO_CALLS
                .iter()
                .any(|word| named.name.eq_ignore_ascii_case(word)))
        {
            self.add(named, Mode::Calls);
        }
    }

    /// The clauses between two brackets. `tables` starts inside a list of tables.
    fn level(&mut self, from: usize, to: usize, tables: bool) {
        if self.depth >= DEPTH {
            return;
        }
        self.depth += 1;
        let (bound, aliases, first) = (self.bound.len(), self.aliases.len(), self.uses.len());
        let targets = self.clauses(from, to.min(self.tokens.len()), tables);
        self.targets(&targets, first, aliases);
        self.bound.truncate(bound);
        self.aliases.truncate(aliases);
        self.depth -= 1;
    }

    /// Returns the names that UPDATE and DELETE change.
    fn clauses(&mut self, from: usize, to: usize, mut tables: bool) -> Vec<Named> {
        let mut targets = Vec::new();
        let mut at = if tables {
            self.item(from, Mode::Read)
        } else {
            from
        };
        // Whether an `ON` condition runs, and whether `USING` names a table.
        let (mut condition, mut using) = (false, false);
        while at < to {
            let token = self.tokens[at];
            let next = at + 1;
            if token.sign("(") {
                let close = self.closes[at];
                if at > from && self.one_of(at - 1, &FROM_INSIDE) {
                    self.arguments(next, close);
                } else {
                    self.level(next, close, false);
                }
                at = close + 1;
                continue;
            }
            if token.sign(",") && tables {
                condition = false;
                at = self.item(next, Mode::Read);
                continue;
            }
            if !token.is_name() {
                at = next;
                continue;
            }
            let before = |words: &[&str]| at > from && self.one_of(at - 1, words);
            let word = if token.kind == Kind::Word {
                token.text.to_ascii_lowercase()
            } else {
                String::new()
            };
            match word.as_str() {
                "with" => {
                    if let Some(behind) = self.with(at) {
                        at = behind;
                        continue;
                    }
                }
                "from" => {
                    // `a IS DISTINCT FROM b`, `FOR VALUES FROM (1) TO (9)`
                    let compares =
                        before(&["distinct"]) && at >= 2 && self.one_of(at - 2, &["is", "not"]);
                    if !compares && !before(&["values"]) {
                        let deletes = before(&["delete"]);
                        using |= deletes;
                        (tables, condition) = (true, false);
                        at = self.item(next, if deletes { Mode::Write } else { Mode::Read });
                        continue;
                    }
                }
                "join" | "straight_join" | "apply" => {
                    (tables, condition) = (true, false);
                    at = self.item(next, Mode::Read);
                    continue;
                }
                "on" => condition = true,
                "into" => {
                    if before(&[
                        "insert",
                        "merge",
                        "replace",
                        "ignore",
                        "overwrite",
                        "delayed",
                    ]) {
                        using |= before(&["merge"]);
                        at = self.item(next, Mode::Write);
                        continue;
                    }
                    (tables, condition) = (false, false);
                }
                "update" => {
                    let name = self.skip(next, &["only", "ignore", "low_priority"]);
                    if !before(&NO_UPDATE)
                        && !(at > from && self.sign(at - 1, ","))
                        && !self.word(name, "set")
                        && let Some(named) = self.name(name)
                        && self
                            .find(name + 1, to.min(name + SET_WITHIN), "set")
                            .is_some()
                    {
                        targets.push(named);
                        (tables, condition) = (true, false);
                        at = self.item(name, Mode::Write);
                        continue;
                    }
                }
                // `MERGE stock USING ..`, `INSERT audit VALUES ..`
                "merge" | "insert"
                    if !before(&NO_UPDATE)
                        && !before(&["insert", "update", "delete"])
                        && !self.one_of(next, &NO_INSERT)
                        && self.tokens.get(next).is_some_and(Token::is_name) =>
                {
                    using |= word == "merge";
                    at = self.item(next, Mode::Write);
                    continue;
                }
                "delete" if !before(&NO_UPDATE) && !self.word(next, "from") => {
                    // `DELETE a, b FROM users a JOIN ..`
                    let mut name = next;
                    let mut named = Vec::new();
                    while let Some(one) = self.name(name) {
                        name = one.next;
                        named.push(one);
                        if !self.sign(name, ",") {
                            break;
                        }
                        name += 1;
                    }
                    if self.word(name, "from") {
                        targets.append(&mut named);
                        at = name;
                        continue;
                    }
                }
                "using" => {
                    if using {
                        using = false;
                        (tables, condition) = (true, false);
                        at = self.item(next, Mode::Read);
                        continue;
                    }
                }
                "references" => {
                    at = self.uses_at(next, Mode::Names);
                    // The columns behind it call nothing.
                    if self.sign(at, "(") {
                        at = self.closes[at] + 1;
                    }
                    continue;
                }
                "truncate" if at == from || !before(&["or", "before", "after"]) => {
                    let table = self.skip(next, &["table"]);
                    if self.tokens.get(table).is_some_and(Token::is_name) {
                        at = self.names(table, to, Mode::Write);
                        continue;
                    }
                }
                "execute" => {
                    let text = if self.word(next, "format") && self.sign(next + 1, "(") {
                        next + 2
                    } else {
                        next
                    };
                    if let Some(&text) = self
                        .tokens
                        .get(text)
                        .filter(|token| matches!(token.kind, Kind::Text | Kind::Body))
                    {
                        self.text(text, false);
                    }
                }
                _ if AFTER_TABLES
                    .iter()
                    .chain(&ENDS_LIST)
                    .any(|end| *end == word.as_str()) =>
                {
                    (tables, condition) = (false, false);
                }
                _ => {
                    // `count(*)`, `shop.total(id)`; behind a table the brackets rename columns.
                    if let Some(named) = self.name(at) {
                        let behind = named.next;
                        let renames = tables && !condition || before(&["as"]);
                        if self.sign(behind, "(") && !renames {
                            self.call(named);
                        }
                        at = behind;
                        // `extract(..)` needs its name at the bracket.
                        continue;
                    }
                }
            }
            at = next;
        }
        targets
    }

    /// `extract(epoch FROM created)`: `FROM` names no table on this level.
    fn arguments(&mut self, from: usize, to: usize) {
        let mut at = from;
        while at < to {
            if self.sign(at, "(") {
                self.level(at + 1, self.closes[at], false);
                at = self.closes[at];
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `r` reads, `w` writes, `n` names, `c` calls, `d` drops; `?` in a text run as SQL.
    fn uses(sql: &str) -> Vec<String> {
        let mut found = Vec::new();
        read(sql, 1, false, |statement| {
            found.extend(statement.uses.iter().map(|used| {
                let mode = match used.mode {
                    Mode::Read => "r",
                    Mode::Write => "w",
                    Mode::Names => "n",
                    Mode::Calls => "c",
                    Mode::Drops => "d",
                };
                let sure = if used.sure { "" } else { "?" };
                let dot = if used.schema.is_empty() { "" } else { "." };
                format!("{mode}{sure} {}{dot}{}", used.schema, used.name)
            }));
        });
        found
    }

    #[test]
    fn clauses_name_tables() {
        let cases: &[(&str, &[&str])] = &[
            // `FROM` inside a function and behind DISTINCT compares or cuts.
            (
                "SELECT extract(epoch FROM created), trim(both ' ' FROM c::text) FROM ev",
                &["r ev"],
            ),
            (
                "SELECT extract(day FROM (SELECT max(d) FROM days)) FROM ev",
                &["r days", "r ev"],
            ),
            (
                "SELECT 1 FROM medium m WHERE m.label IS DISTINCT FROM label",
                &["r medium"],
            ),
            ("SELECT 1 FROM a WHERE x IS NOT DISTINCT FROM b", &["r a"]),
            ("SELECT DISTINCT x FROM a", &["r a"]),
            // Names of WITH hide tables where they are visible.
            ("WITH t AS (SELECT * FROM src) SELECT * FROM t", &["r src"]),
            ("WITH t AS (SELECT * FROM t) SELECT * FROM t", &["r t"]),
            (
                "WITH RECURSIVE t (n) AS (SELECT 1 UNION SELECT n FROM t) SELECT * FROM t, b",
                &["r b"],
            ),
            ("WITH t AS (SELECT 1) SELECT * FROM shop.t", &["r shop.t"]),
            (
                "SELECT * FROM (WITH t AS (SELECT 1) SELECT * FROM t) q JOIN t ON true",
                &["r t"],
            ),
            (
                "WITH gone AS (DELETE FROM a RETURNING *) INSERT INTO b SELECT * FROM gone",
                &["w a", "w b"],
            ),
            // Lists, brackets and joins.
            (
                "SELECT * FROM a x, ONLY b, c AS z WHERE x.id = 1",
                &["r a", "r b", "r c"],
            ),
            (
                "SELECT * FROM (a JOIN b ON a.id = b.id), c",
                &["r a", "r b", "r c"],
            ),
            (
                "SELECT * FROM a JOIN b ON lower(a.x) = f(b.y), c",
                &["r a", "r b", "c lower", "c f", "r c"],
            ),
            (
                "SELECT * FROM a CROSS JOIN LATERAL f(a.id) AS t(x, y)",
                &["r a", "c f"],
            ),
            (
                "SELECT*FROM(SELECT*FROM a)q JOIN\"b\"ON true",
                &["r a", "r b"],
            ),
            ("SELECT * FROM a JOIN b USING (id)", &["r a", "r b"]),
            // Writes.
            (
                "DELETE FROM a USING b, c WHERE a.id = b.id",
                &["w a", "r b", "r c"],
            ),
            (
                "UPDATE a SET n = 1 FROM b WHERE a.id = b.id",
                &["w a", "r b"],
            ),
            ("UPDATE a, b SET a.n = b.n", &["w a", "r b"]),
            (
                "INSERT INTO a (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = 1",
                &["w a"],
            ),
            (
                "MERGE INTO a USING (SELECT * FROM b) s ON true WHEN MATCHED THEN UPDATE SET n = 1",
                &["w a", "r b"],
            ),
            ("TRUNCATE TABLE a, ONLY b", &["w a", "w b"]),
            ("SELECT 1 FROM a FOR UPDATE SKIP LOCKED", &["r a"]),
            ("SELECT 1 FROM a FOR NO KEY UPDATE OF a", &["r a"]),
            (
                "COPY a (id) FROM stdin;\n1\tFROM b\n\\.\nSELECT * FROM c",
                &["w a", "r c"],
            ),
            ("COPY (SELECT * FROM a) TO '/tmp/a'", &["r a"]),
            // Definitions.
            (
                "CREATE TABLE b (id int REFERENCES a, x int REFERENCES s.c (id) ON UPDATE CASCADE)",
                &["n a", "n s.c"],
            ),
            ("CREATE TABLE p (LIKE a INCLUDING ALL)", &["n a"]),
            (
                "CREATE TABLE q PARTITION OF a FOR VALUES FROM (1) TO (9)",
                &["n a"],
            ),
            ("CREATE TABLE r () INHERITS (a, b)", &["n a", "n b"]),
            ("CREATE TABLE c AS SELECT * FROM a", &["r a"]),
            (
                "ALTER TABLE ONLY a ADD CONSTRAINT x FOREIGN KEY (b_id) REFERENCES b(id)",
                &["w a", "n b"],
            ),
            (
                "CREATE UNIQUE INDEX CONCURRENTLY i ON ONLY a USING btree (lower(x))",
                &["n a"],
            ),
            ("DROP TABLE IF EXISTS a, b CASCADE", &["d a", "d b"]),
            ("COMMENT ON TABLE a IS 'about FROM b'", &["n a"]),
            (
                "CREATE TRIGGER t BEFORE INSERT OR UPDATE OF id ON a FOR EACH ROW EXECUTE FUNCTION s.touch()",
                &["n a", "c s.touch"],
            ),
            (
                "CREATE CONSTRAINT TRIGGER t AFTER UPDATE ON a WHEN (OLD.x IS DISTINCT FROM NEW.x) EXECUTE PROCEDURE touch()",
                &["n a", "c touch"],
            ),
            (
                "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET n = 1; DELETE FROM c; END; SELECT * FROM d",
                &["n a", "w b", "w c", "r d"],
            ),
            // Bodies.
            (
                "CREATE FUNCTION f() RETURNS void AS $x$ BEGIN DELETE FROM a; IF true THEN UPDATE b SET n = 1; END IF; END $x$",
                &["w a", "w b"],
            ),
            (
                "CREATE FUNCTION f() RETURNS SETOF a LANGUAGE sql AS 'SELECT * FROM a'",
                &["n a", "r a"],
            ),
            (
                "CREATE FUNCTION f() RETURNS int LANGUAGE plpython3u AS $$ from b import c $$",
                &[],
            ),
            (
                "CREATE PROCEDURE p() BEGIN SELECT CASE WHEN 1 THEN 2 END FROM a; INSERT INTO b VALUES (1); END; SELECT * FROM c",
                &["r a", "w b", "r c"],
            ),
            (
                "DELIMITER //\nCREATE PROCEDURE p() BEGIN DELETE FROM a; END//\nDELIMITER ;\nSELECT * FROM b;",
                &["w a", "r b"],
            ),
            (
                "DO $$ BEGIN PERFORM f(1); DELETE FROM a; END $$",
                &["c f", "w a"],
            ),
            // What is put together at run time.
            (
                "DO $$ BEGIN EXECUTE 'DELETE FROM a'; EXECUTE format('DELETE FROM %I', t); EXECUTE format('DELETE FROM b_%s', t); END $$",
                &["w? a"],
            ),
            ("SELECT * FROM users_{{ shard }}", &[]),
            // Texts, comments and names with signs.
            (
                "DO $$ BEGIN RAISE EXCEPTION 'cannot update a; it''s gone from b'; END $$",
                &[],
            ),
            (
                "/* licence; text */ SELECT * /* FROM b; /* nested */ */ FROM a -- FROM c",
                &["r a"],
            ),
            (
                "SELECT * FROM \"x-venues\" JOIN \"My Table\" ON true JOIN [Order Details] ON true",
                &["r x-venues", "r My Table", "r Order Details"],
            ),
            ("SELECT a[1], 'it\\'s from b', E'\\\\' FROM `c`", &["r c"]),
            ("SELECT '\\', x FROM a", &["r a"]),
            (
                "GRANT SELECT, UPDATE ON a TO b; REVOKE ALL ON a FROM c",
                &[],
            ),
            ("FETCH NEXT FROM cur", &[]),
            ("CALL shop.pay(1)", &["c shop.pay"]),
            (
                "SELECT count(*), coalesce(g(id), 0) FROM a",
                &["c g", "r a"],
            ),
            // Ends of statements and batches.
            (
                "DELIMITER $$\nCREATE PROCEDURE p() BEGIN DELETE FROM a; END$$\nDELIMITER ;\nCREATE TABLE t2 (id int REFERENCES b);",
                &["w a", "n b"],
            ),
            (
                "CREATE PROCEDURE p AS\nBEGIN TRAN\nDELETE FROM a\nCOMMIT TRAN\nGO\nCREATE VIEW v AS SELECT * FROM b\nGO",
                &["w a", "r b"],
            ),
            (
                "CREATE TABLE event (begin int, \"case\" int);\nCREATE TABLE t2 (id int REFERENCES b);",
                &["n b"],
            ),
            (
                "CREATE TABLE t1 (id int)\nINSERT INTO audit VALUES (1)\nCREATE TABLE t2 (id int REFERENCES b)",
                &["w audit", "n b"],
            ),
            ("SET NOCOUNT ON\nDELETE FROM a", &["w a"]),
            (
                "CREATE FUNCTION f RETURN NUMBER IS n NUMBER; BEGIN SELECT id INTO n FROM a; RETURN n; END;\n/\nSELECT * FROM b;",
                &["r a", "r b"],
            ),
            // Names that the statement gives its tables.
            ("UPDATE u SET n = 1 FROM users u", &["w users"]),
            (
                "DELETE u FROM users u JOIN b ON b.id = u.id",
                &["w users", "r b"],
            ),
            (
                "DELETE a, b FROM a JOIN b ON true JOIN c ON true",
                &["w a", "w b", "r c"],
            ),
            (
                "MERGE stock USING delta ON true WHEN NOT MATCHED THEN INSERT (id) VALUES (1)",
                &["w stock", "r delta"],
            ),
            ("INSERT audit VALUES (1)", &["w audit"]),
            // The list of tables ends.
            (
                "INSERT INTO a SELECT * FROM b ON DUPLICATE KEY UPDATE x = 1, users = 2",
                &["w a", "r b"],
            ),
            ("SELECT x, y FROM a INTO total, users", &["r a"]),
            (
                "SELECT * FROM a LATERAL VIEW explode(m) t AS k, users",
                &["r a", "c explode"],
            ),
            (
                "DELETE FROM a USING b JOIN c USING (users)",
                &["w a", "r b", "r c"],
            ),
            // Kinds that are no table.
            ("CREATE STREAM st ON TABLE orders", &[]),
            (
                "CREATE DEFINER=`root`@`localhost` VIEW v AS SELECT * FROM `shop`.`a`",
                &["r shop.a"],
            ),
            ("SELECT * FROM `project.shop.a`", &["r shop.a"]),
            // Quotes, comments and templates.
            (
                "SELECT 'the users\\' table' FROM a; SELECT * FROM b",
                &["r a", "r b"],
            ),
            (
                "SELECT 'C:\\', 'x' FROM a; SELECT * FROM b",
                &["r a", "r b"],
            ),
            (
                "SELECT `x`, \"6\\\" pipe\" FROM a; # don't\nSELECT * FROM b",
                &["r a", "r b"],
            ),
            (
                "// don't\n{# don't #}{% if it's %}SELECT [User's] FROM a",
                &["r a"],
            ),
            (
                "/* migrations/*.sql */ SELECT * FROM a; /* b */ SELECT * FROM b",
                &["r a", "r b"],
            ),
            ("/*!50001 CREATE VIEW v AS SELECT * FROM a */;", &["r a"]),
            ("SELECT query failed; update users now", &[]),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter(|(sql, expected)| uses(sql) != *expected)
            .map(|(sql, expected)| format!("{sql}\n  {:?}\n  {expected:?}", uses(sql)))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Whatever is cut off or nested, the reader comes to an end.
    #[test]
    fn broken_sources_end() {
        let source = "CREATE TABLE a (id int REFERENCES b (id), LIKE c);\nCREATE FUNCTION f() RETURNS int AS $$ BEGIN EXECUTE format('x %I', E'\\''); WITH q AS (SELECT * FROM (a JOIN b ON (1)) x) SELECT [a b] FROM \"q\"; END $$;\nDELIMITER //\nCOPY a FROM stdin;\n1\n\\.\n/* é */ SELECT 'ü' FROM ä//";
        for (end, _) in source.char_indices() {
            uses(&source[..end]);
            uses(&source[end..]);
        }
        uses(&"SELECT * FROM (".repeat(5000));
        uses(&"WITH a AS (".repeat(5000));
        uses(&"CASE BEGIN ".repeat(5000));
        uses(&"CREATE FUNCTION f() BEGIN ".repeat(5000));
        uses(&"[a ".repeat(200_000));
    }
}
