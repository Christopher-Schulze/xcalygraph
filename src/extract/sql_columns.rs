//! Where SQL names a column of a table: in `.sql` files and inside string literals of code. Read
//! from the source when somebody asks (`src/app/query/columns.rs`), never stored.

use super::field_uses::Access;
use super::sql_statements::{self, Use};
use super::sql_tokens::{Kind, Token, Tokens};
use crate::domain::filetype::FileType;

/// One place that names a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ColumnUse {
    pub line: u32,
    pub access: Access,
    /// The statement names no other table, or the column names its own.
    pub sure: bool,
    /// `*`: every column.
    pub all: bool,
}

/// Words behind a table that are no name for it.
const NO_ALIAS: [&str; 34] = [
    "where",
    "on",
    "set",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "outer",
    "natural",
    "order",
    "group",
    "limit",
    "offset",
    "values",
    "select",
    "using",
    "union",
    "except",
    "intersect",
    "having",
    "returning",
    "default",
    "for",
    "window",
    "fetch",
    "when",
    "then",
    "partition",
    "with",
    "use",
    "force",
    "lateral",
];

/// The uses of `table.column` in a source.
pub fn uses(file_type: FileType, text: &str, table: &str, column: &str) -> Vec<ColumnUse> {
    let mut found = Vec::new();
    if file_type == FileType::Sql {
        in_sql(text, 1, false, table, column, &mut found);
    } else {
        for (offset, literal) in super::sql::statements_in(text) {
            let line = 1 + memchr::memchr_iter(b'\n', &text.as_bytes()[..offset]).count() as u32;
            in_sql(literal, line, true, table, column, &mut found);
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

fn in_sql(
    text: &str,
    line: u32,
    escaped: bool,
    table: &str,
    column: &str,
    found: &mut Vec<ColumnUse>,
) {
    sql_statements::read(text, line, escaped, |statement| {
        let defines = statement
            .object
            .as_ref()
            .is_some_and(|object| object.name.eq_ignore_ascii_case(table));
        let named = statement
            .uses
            .iter()
            .any(|used| used.name.eq_ignore_ascii_case(table));
        if defines || !named {
            return;
        }
        let Some(source) = text.get(statement.start..statement.end) else {
            return;
        };
        let tokens: Vec<Token> = Tokens::new(source, statement.line, escaped).collect();
        let reader = Reader {
            tokens: &tokens,
            uses: &statement.uses,
            start: statement.start,
            table,
        };
        reader.read(column, found);
    });
}

struct Reader<'s, 't> {
    tokens: &'s [Token<'t>],
    uses: &'s [Use],
    start: usize,
    table: &'s str,
}

impl Reader<'_, '_> {
    fn at(&self, index: usize) -> Option<&Token<'_>> {
        self.tokens.get(index)
    }

    fn sign(&self, index: usize, sign: &str) -> bool {
        self.at(index).is_some_and(|token| token.sign(sign))
    }

    fn is(&self, index: usize, words: &[&str]) -> bool {
        self.at(index)
            .is_some_and(|token| words.iter().any(|word| token.is(word)))
    }

    /// Names that stand for the table here, its own included.
    fn names(&self) -> Vec<&str> {
        let mut names = vec![self.table];
        for used in self.uses {
            if !used.name.eq_ignore_ascii_case(self.table) {
                continue;
            }
            let end = used.end - self.start.min(used.end);
            let Some(at) = self.tokens.iter().position(|token| token.end == end) else {
                continue;
            };
            let next = at + 1 + usize::from(self.is(at + 1, &["as"]));
            if let Some(alias) = self.at(next)
                && alias.is_name()
                && !(alias.kind == Kind::Word && self.is(next, &NO_ALIAS))
            {
                names.push(alias.text);
            }
        }
        names
    }

    /// The tables that the statement names.
    fn is_alone(&self) -> bool {
        self.uses
            .iter()
            .filter(|used| used.mode != sql_statements::Mode::Calls)
            .all(|used| used.name.eq_ignore_ascii_case(self.table))
    }

    fn read(&self, column: &str, found: &mut Vec<ColumnUse>) {
        let names = self.names();
        let alone = self.is_alone();
        let own = |name: &str| names.iter().any(|known| known.eq_ignore_ascii_case(name));
        // Brackets that list the columns of an INSERT, and whether SET values are read.
        let mut depth = 0_i32;
        let mut listed: Option<i32> = None;
        let mut setting: Option<i32> = None;
        for (index, token) in self.tokens.iter().enumerate() {
            if token.sign("(") {
                depth += 1;
                let into = index
                    .checked_sub(1)
                    .and_then(|at| self.at(at))
                    .is_some_and(|before| before.is_name() && own(before.text));
                let insert = self
                    .tokens
                    .iter()
                    .take(index)
                    .rev()
                    .take(4)
                    .any(|before| before.is("into"));
                if into && insert {
                    listed = Some(depth);
                }
                continue;
            }
            if token.sign(")") {
                if listed == Some(depth) {
                    listed = None;
                }
                depth -= 1;
                if setting.is_some_and(|level| depth < level) {
                    setting = None;
                }
                continue;
            }
            if token.is("set") {
                setting = Some(depth);
                continue;
            }
            if setting == Some(depth) && self.is(index, &["where", "from", "returning", "on"]) {
                setting = None;
            }
            let qualifier = (index >= 2 && self.sign(index - 1, "."))
                .then(|| self.at(index - 2))
                .flatten()
                .filter(|name| name.is_name());
            if token.sign("*") {
                let selects = match qualifier {
                    Some(name) => own(name.text),
                    None => {
                        index > 0 && self.is(index - 1, &["select", "distinct", "all", "returning"])
                    }
                };
                if selects {
                    found.push(ColumnUse {
                        line: token.line,
                        access: Access::Read,
                        sure: alone || qualifier.is_some(),
                        all: true,
                    });
                }
                continue;
            }
            if !token.is_name() || !token.text.eq_ignore_ascii_case(column) {
                continue;
            }
            // `AS isbn` names a result, `isbn(` calls, `isbn.x` is a table.
            if index > 0 && self.is(index - 1, &["as"])
                || self.sign(index + 1, "(")
                || self.sign(index + 1, ".")
            {
                continue;
            }
            let sure = match qualifier {
                Some(name) if own(name.text) => true,
                // The row of a trigger or a conflict.
                Some(name) if ["excluded", "new", "old"].iter().any(|row| name.is(row)) => false,
                Some(_) => continue,
                None => alone,
            };
            let first = match qualifier {
                Some(_) => index - 2,
                None => index,
            };
            let target = setting == Some(depth)
                && self.sign(index + 1, "=")
                && first > 0
                && (self.is(first - 1, &["set"]) || self.sign(first - 1, ","));
            let access = match listed.is_some() || target {
                true => Access::Write,
                false => Access::Read,
            };
            found.push(ColumnUse {
                line: token.line,
                access,
                sure,
                all: false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(file_type: FileType, source: &str) -> String {
        let uses = uses(file_type, source, "books", "isbn");
        let one = |it: &ColumnUse| {
            let access = match it.access {
                Access::Write => "w",
                _ => "r",
            };
            let all = if it.all { "*" } else { "" };
            let sure = if it.sure { "" } else { "?" };
            format!("{access}{all}{}{sure}", it.line)
        };
        uses.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_column_is_read_and_written_where_its_table_is_named() {
        for (source, expected) in [
            ("SELECT isbn FROM books;", "r1"),
            ("SELECT title\nFROM books\nWHERE isbn = $1;", "r3"),
            ("SELECT * FROM books;", "r*1"),
            ("SELECT count(*) FROM books;", ""),
            ("SELECT isbn FROM authors;", ""),
            ("INSERT INTO books (title, isbn) VALUES ($1, $2);", "w1"),
            ("INSERT INTO books (title) SELECT isbn FROM authors;", "r1?"),
            (
                "UPDATE books SET title = $1, isbn = $2 WHERE isbn = $3;",
                "w1 r1",
            ),
            ("UPDATE books SET title = isbn;", "r1"),
            ("DELETE FROM books WHERE isbn IN (1);", "r1"),
            (
                "SELECT b.isbn, a.isbn FROM books b JOIN authors AS a ON a.id = b.id;",
                "r1",
            ),
            (
                "SELECT isbn FROM books b JOIN authors a ON a.id = b.id;",
                "r1?",
            ),
            ("SELECT title AS isbn FROM books;", ""),
            ("SELECT 'isbn' FROM books; -- isbn", ""),
            ("SELECT \"isbn\" FROM shop.\"books\";", "r1"),
            ("SELECT books.* FROM books, authors;", "r*1"),
            ("CREATE TABLE books (isbn text);", ""),
            ("CREATE INDEX i ON books (isbn);", "r1"),
            (
                "INSERT INTO books (isbn) VALUES (1) ON CONFLICT (isbn) DO UPDATE SET isbn = excluded.isbn;",
                "w1 r1? r1",
            ),
            ("SELECT isbn FROM books; SELECT isbn FROM authors;", "r1"),
        ] {
            assert_eq!(said(FileType::Sql, source), expected, "{source}");
        }
    }

    #[test]
    fn literals_of_code_hold_statements() {
        for (file_type, source, expected) in [
            (
                FileType::Go,
                "const q = `-- name: Get :one\nSELECT isbn\nFROM books`\n",
                "r2",
            ),
            (
                FileType::Python,
                "x = 1\ndb.execute(\"SELECT isbn FROM books\")\n",
                "r2",
            ),
            (FileType::Php, "$isbn = $books->isbn;", ""),
        ] {
            assert_eq!(said(file_type, source), expected, "{source}");
        }
    }
}
