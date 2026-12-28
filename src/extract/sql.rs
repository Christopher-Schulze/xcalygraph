//! SQL facts (`docs/documentation.md`, Facts and Resolution): tables, views, routines and types
//! from the statements of `.sql` files, and the tables, views and routines that SQL names there and
//! inside string literals of code (`sql_statements.rs`).

use super::sql_statements::{self, Mode, Use};
use crate::domain::facts::{
    self, Coverage, Facts, FieldName, Fields, NO_ARITY, Ref, RefKind, SymKind, Symbol, TableAccess,
    TableName,
};
use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use tree_sitter::Node;

/// Statement keywords that make a string literal SQL.
const STATEMENT_KEYWORDS: [&str; 8] = [
    "select", "insert", "update", "delete", "merge", "with", "truncate", "refresh",
];

/// Words after which a table or view name follows in DML.
const TABLE_KEYWORDS: [&str; 5] = ["from", "join", "into", "update", "table"];

/// The objects that a `.sql` file defines, with the tables and routines that they and its other
/// statements name.
pub fn objects(text: &str, facts: &mut Facts) {
    let mut search_path: Option<String> = None;
    let mut found: Vec<(Option<u32>, Use, Option<String>)> = Vec::new();
    let mut own: HashSet<String> = HashSet::default();
    sql_statements::read(text, 1, false, |statement| {
        if statement.search_path.is_some() {
            search_path = statement.search_path;
        }
        let scope = statement.object.map(|object| {
            let source = text.get(statement.start..statement.end).unwrap_or_default();
            let head = source.split('(').next().unwrap_or_default();
            own.insert(object.name.to_ascii_lowercase());
            let schema = if object.schema.is_empty() {
                search_path.clone().unwrap_or_default()
            } else {
                object.schema
            };
            facts.symbols.push(Symbol {
                kind: Some(object.kind),
                name: object.name.as_str().into(),
                owner: if facts::is_default_schema(&schema) {
                    Name::default()
                } else {
                    schema.as_str().into()
                },
                line: statement.line,
                end_line: statement.end_line,
                signature: facts::clip(&facts::normalize_space(head), 160).into(),
                exported: true,
                ..Symbol::default()
            });
            let symbol = (facts.symbols.len() - 1) as u32;
            let (names, types) = object.columns;
            if !names.is_empty() {
                facts.fields.push(Fields {
                    owner: symbol,
                    names: names.into_iter().map(FieldName::Text).collect(),
                    types,
                });
            }
            symbol
        });
        found.extend(
            statement
                .uses
                .into_iter()
                .map(|used| (scope, used, search_path.clone())),
        );
    });
    named_queries(text, facts, &mut found);
    // `DROP TABLE IF EXISTS users` in front of its definition says nothing.
    found.retain(|(_, used, _)| {
        used.mode != Mode::Drops || !own.contains(&used.name.to_ascii_lowercase())
    });
    push_uses(facts, found);
}

/// `queries` references from SQL statements inside string literals of a code file; the scope is
/// the innermost symbol around the literal.
pub fn embedded_queries(text: &str, root: Option<Node<'_>>, facts: &mut Facts) {
    if !may_quote_a_statement(text.as_bytes()) {
        return;
    }
    embedded_from_literals(text, &string_literals(text, root), facts);
}

/// `-- name: GetBook :one` names the statement below it for a generator (sqlc and others).
fn named_queries(text: &str, facts: &mut Facts, found: &mut [(Option<u32>, Use, Option<String>)]) {
    let mut open: Option<(&str, u32)> = None;
    let mut last = 0_u32;
    let mut names: Vec<(&str, u32, u32)> = Vec::new();
    for (line, content) in (1_u32..).zip(text.lines()) {
        if let Some(name) = super::outside_names::query_name(content) {
            names.extend(open.map(|(name, start)| (name, start, last)));
            open = Some((name, line));
        }
        if !content.trim().is_empty() {
            last = line;
        }
    }
    names.extend(open.map(|(name, start)| (name, start, last)));
    for (name, line, end_line) in names {
        let symbol = facts.symbols.len() as u32;
        facts.symbols.push(Symbol {
            kind: Some(SymKind::Op),
            name: format!("query {name}").as_str().into(),
            line,
            end_line,
            exported: true,
            ..Symbol::default()
        });
        for (scope, used, _) in &mut *found {
            if scope.is_none() && (line..=end_line).contains(&used.line) {
                *scope = Some(symbol);
            }
        }
    }
}

/// Bytes of the comment lines before a statement.
fn comments_in_front(text: &str) -> usize {
    let comment = |line: &str| {
        let line = line.trim();
        line.is_empty()
            || line.starts_with("--")
            || line.starts_with("/*") && line.find("*/") == Some(line.len() - 2)
    };
    let lines = text.split_inclusive('\n');
    lines.take_while(|line| comment(line)).map(str::len).sum()
}

/// Texts inside string literals that start like a statement, with their place; the leading
/// `-- name: X :many` of generators is left out.
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
pub(super) fn statements_in(text: &str) -> Vec<(usize, &str)> {
    if !may_quote_a_statement(text.as_bytes()) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (offset, full) in string_literals(text, None) {
        let skipped = comments_in_front(full);
        let literal = &full[skipped.min(full.len())..];
        let first = literal
            .trim_start_matches(|ch: char| ch == '(' || ch.is_whitespace())
            .split_whitespace()
            .next()
            .unwrap_or_default();
        if STATEMENT_KEYWORDS
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(first))
        {
            found.push((offset + skipped, literal));
        }
    }
    found
}

/// The per-literal half of [`embedded_queries`], over caller-supplied `(content offset,
/// inner text)` literals in document order. The fast skim passes its lexer string tokens.
pub(in crate::extract) fn embedded_from_literals(
    text: &str,
    literals: &[(usize, &str)],
    facts: &mut Facts,
) {
    if !may_quote_a_statement(text.as_bytes()) {
        return;
    }
    let mut found: Vec<(Option<u32>, Use, Option<String>)> = Vec::new();
    // Literals come in order, so the lines are counted once.
    let (mut counted, mut lines) = (0, 1);
    for &(offset, full) in literals {
        // Leading `-- name: X :many` lines (sqlc and similar generators) precede the statement.
        let skipped = comments_in_front(full);
        let literal = &full[skipped.min(full.len())..];
        let offset = offset + skipped;
        let first = literal
            .trim_start_matches(|ch: char| ch == '(' || ch.is_whitespace())
            .split_whitespace()
            .next()
            .unwrap_or_default();
        if !STATEMENT_KEYWORDS
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(first))
        {
            continue;
        }
        // Line breaks around a keyword, written out or escaped, separate like blanks.
        let lower = literal
            .to_ascii_lowercase()
            .replace("\\n", " ")
            .replace("\\t", " ")
            .replace(['\n', '\t', '\r'], " ");
        let names_directly = ["truncate", "refresh"]
            .iter()
            .any(|word| first.eq_ignore_ascii_case(word));
        let updates = first.eq_ignore_ascii_case("update") && lower.contains(" set ");
        if !names_directly
            && !updates
            // `SELECT refresh_totals($1)` runs a function without a table.
            && !(first == "SELECT" && literal.contains('('))
            && !TABLE_KEYWORDS
                .iter()
                .any(|keyword| lower.contains(&format!(" {keyword} ")))
        {
            continue;
        }
        // Prose ("select a seat from the menu") is no SQL: an upper-case statement keyword or a
        // further SQL token is required.
        let upper_keyword = first.chars().all(|ch| ch.is_ascii_uppercase())
            || full[..skipped.min(full.len())].contains(" name: ");
        let sql_token = [
            " where ",
            " values",
            " set ",
            " join ",
            " order by ",
            " group by ",
            " limit ",
            " returning ",
            "*",
            "=",
            "?",
            "$1",
            " on ",
        ]
        .iter()
        .any(|token| lower.contains(token));
        if !upper_keyword && !sql_token {
            continue;
        }
        // `with data from users where possible` could be both.
        let sure = upper_keyword
            || ["*", "=", " ?", "(?", "$1", "%s", " :"]
                .iter()
                .any(|sign| lower.contains(sign));
        let passed = text.get(counted..offset).unwrap_or_default();
        lines += memchr::memchr_iter(b'\n', passed.as_bytes()).count() as u32;
        counted = counted.max(offset);
        let line = lines;
        let scope = facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| symbol.line <= line && line <= symbol.end_line)
            .max_by_key(|(_, symbol)| symbol.line)
            .map(|(index, _)| index as u32);
        // `"SELECT * FROM users_" + shard`: the name goes on behind the literal.
        // Another literal right behind belongs to it as well.
        let behind = text.get(offset + literal.len()..).unwrap_or_default();
        let behind = ["\"\"\"", "\'\'\'", "\"", "\'", "`"]
            .iter()
            .find_map(|quote| behind.strip_prefix(quote))
            .unwrap_or(behind)
            .trim_start();
        let goes_on = ["+", "||", ". ", ".$", "..", "<>", "&", "\"", "\'", "`"]
            .iter()
            .any(|sign| behind.starts_with(sign))
            // `"..".SHARD` of PHP, not `"..".trim()`
            || behind
                .strip_prefix('.')
                .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_uppercase()));
        sql_statements::read(literal, line, true, |statement| {
            found.extend(
                statement
                    .uses
                    .into_iter()
                    .filter(|used| !(goes_on && used.end == literal.len()))
                    .map(|mut used| {
                        used.sure &= sure;
                        (scope, used, None)
                    }),
            );
        });
    }
    push_uses(facts, found);
}

/// Use the already parsed host tree to keep comments out of embedded SQL without copying it.
pub fn post_parse(
    source: &[u8],
    root: Node<'_>,
    parsed: &mut super::engine::Parsed,
    capture_identities: bool,
) {
    let Ok(text) = std::str::from_utf8(source) else {
        parsed.facts.coverage = parsed.facts.coverage.max(Coverage::ParseErrors);
        if capture_identities {
            parsed.incomplete = true;
            parsed.identities.fill(None);
        }
        return;
    };
    embedded_queries(text, Some(root), &mut parsed.facts);
}

/// One reference per scope, name and kind of use.
fn push_uses(facts: &mut Facts, found: Vec<(Option<u32>, Use, Option<String>)>) {
    let mut seen: HashSet<(Option<u32>, String, String, Mode)> = HashSet::default();
    for (scope, used, search_path) in found {
        let key = (
            scope,
            used.schema.to_ascii_lowercase(),
            used.name.to_ascii_lowercase(),
            used.mode,
        );
        if !seen.insert(key) {
            continue;
        }
        let access = match used.mode {
            Mode::Read | Mode::Names => TableAccess::Read,
            Mode::Write | Mode::Drops => TableAccess::Write,
            Mode::Calls => TableAccess::Call,
        };
        let (schema, stated) = match search_path {
            Some(path) if used.schema.is_empty() => (path, false),
            _ => (used.schema, true),
        };
        let named = TableName {
            access,
            sure: used.sure,
            schema: &schema,
            stated,
        };
        facts.refs.push(Ref {
            kind: RefKind::Query,
            name: used.name.as_str().into(),
            qualifier: named.encode().map(|text| text.as_str().into()),
            scope,
            line: used.line,
            arity: NO_ARITY,
            byte: crate::domain::facts::NO_BYTE,
        });
    }
}

/// String literals (`"..."`, `'...'`, `` `...` ``, triple quotes) with the byte offset of their
/// content; escapes honored, lines kept.
/// False when no quote is followed by a statement keyword or a leading SQL comment: no literal can
/// hold a query, wherever comments and strings begin. Most source files end here.
fn may_quote_a_statement(bytes: &[u8]) -> bool {
    memchr::memchr3_iter(b'"', b'\'', b'`', bytes).any(|quote| {
        let rest = &bytes[quote + 1..];
        let start = rest
            .iter()
            .position(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'"' | b'\'' | b'`'))
            .unwrap_or(rest.len());
        let rest = &rest[start..];
        rest.starts_with(b"--")
            || rest.starts_with(b"/*")
            || STATEMENT_KEYWORDS.iter().any(|keyword| {
                rest.get(..keyword.len())
                    .is_some_and(|word| word.eq_ignore_ascii_case(keyword.as_bytes()))
            })
    })
}

/// Source ranges of comments that can mask a quote, in ascending order.
fn comment_ranges(root: Node<'_>, bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let mut comment_kinds = vec![None; root.language().node_kind_count()];
    let mut ranges = Vec::new();
    let mut cursor = root.walk();
    let mut quotes = memchr::memchr3_iter(b'"', b'\'', b'`', bytes).peekable();
    loop {
        let node = cursor.node();
        let start = node.start_byte();
        while quotes.peek().is_some_and(|&quote| quote < start) {
            quotes.next();
        }
        let Some(&quote) = quotes.peek() else {
            return ranges;
        };
        if quote < node.end_byte() {
            // Error nodes carry a kind id outside the language's table.
            let comment = comment_kinds
                .get_mut(usize::from(node.kind_id()))
                .is_some_and(|kind: &mut Option<bool>| {
                    *kind.get_or_insert_with(|| node.kind().contains("comment"))
                });
            if comment {
                ranges.push(node.byte_range());
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return ranges;
            }
        }
    }
}

fn string_literals<'a>(text: &'a str, root: Option<Node<'_>>) -> Vec<(usize, &'a str)> {
    let comments = root.map_or_else(Vec::new, |root| comment_ranges(root, text.as_bytes()));
    literals_between(text, &comments)
}

/// The statements in the strings of a file that a token reader has read.
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-fortran",
    feature = "lang-groovy",
    feature = "lang-julia",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-zig"
))]
pub(in crate::extract) fn embedded_outside(
    text: &str,
    comments: Vec<std::ops::Range<usize>>,
    facts: &mut Facts,
) {
    if may_quote_a_statement(text.as_bytes()) {
        embedded_from_literals(text, &literals_between(text, &comments), facts);
    }
}

/// What stands between quotes outside of comments.
fn literals_between<'a>(
    text: &'a str,
    comments: &[std::ops::Range<usize>],
) -> Vec<(usize, &'a str)> {
    let mut literals = Vec::new();
    let bytes = text.as_bytes();
    let mut next_comment = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !matches!(byte, b'"' | b'\'' | b'`') {
            index += 1;
            continue;
        }
        while comments
            .get(next_comment)
            .is_some_and(|comment| comment.end <= index)
        {
            next_comment += 1;
        }
        if let Some(comment) = comments.get(next_comment)
            && comment.start <= index
        {
            index = comment.end;
            continue;
        }
        let triple = bytes[index..].starts_with(&[byte, byte, byte]);
        let delimiter = if triple { 3 } else { 1 };
        let start = index + delimiter;
        let mut end = start;
        let mut found = None;
        while end < bytes.len() {
            if bytes[end] == b'\\' {
                end += 2;
                continue;
            }
            if bytes[end] == byte && (!triple || bytes[end..].starts_with(&[byte, byte, byte])) {
                found = Some(end);
                break;
            }
            if bytes[end] == b'\n' && byte == b'\'' && !triple {
                break;
            }
            end += 1;
        }
        match found {
            Some(close) => {
                if let Some(content) = text.get(start..close) {
                    literals.push((start, content));
                }
                index = close + delimiter;
            }
            None => index = start,
        }
    }
    literals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(facts: &Facts) -> (Vec<String>, Vec<String>) {
        let symbols = facts
            .symbols
            .iter()
            .map(|symbol| {
                format!(
                    "{}-{} {:?} {}",
                    symbol.line,
                    symbol.end_line,
                    symbol.kind(),
                    symbol.name
                )
            })
            .collect();
        let refs = facts
            .refs
            .iter()
            .map(|reference| {
                let scope = reference.scope.map_or("-".to_owned(), |scope| {
                    facts.symbols[scope as usize].name.to_string()
                });
                format!("{} {scope} -> {}", reference.line, reference.name)
            })
            .collect();
        (symbols, refs)
    }

    #[test]
    fn ddl_objects_columns_and_view_queries() {
        let mut facts = Facts::default();
        objects(
            "-- schema; with a comment\nCREATE TABLE IF NOT EXISTS public.\"Users\" (\n  id serial PRIMARY KEY,\n  email text NOT NULL,\n  CONSTRAINT uq UNIQUE (email)\n);\n\nCREATE OR REPLACE VIEW active_users AS\n  SELECT u.id FROM users u JOIN orders o ON o.user_id = u.id;\n\nCREATE FUNCTION touch() RETURNS trigger AS $$\nBEGIN UPDATE audit SET n = n + 1; RETURN NEW; END;\n$$ LANGUAGE plpgsql;\n",
            &mut facts,
        );
        let (symbols, refs) = summary(&facts);
        assert_eq!(
            symbols,
            ["2-6 Table Users", "8-9 View active_users", "11-13 Fn touch"]
        );
        assert_eq!(
            facts.fields[0].names,
            [
                FieldName::Text("id".to_owned()),
                FieldName::Text("email".to_owned())
            ]
        );
        assert_eq!(facts.fields[0].types, ["serial", "text"]);
        assert_eq!(
            refs,
            [
                "9 active_users -> users",
                "9 active_users -> orders",
                "12 touch -> audit"
            ]
        );
    }

    #[test]
    fn unicode_sql_preserves_statement_boundaries_and_source_lines() {
        let mut facts = Facts::default();
        objects(
            "-- café\nCREATE TABLE accounts (id integer);\nSELECT café FROM accounts;\nSELECT 'hé;llo' FROM accounts;\n",
            &mut facts,
        );
        let (symbols, refs) = summary(&facts);
        assert_eq!(symbols, ["2-2 Table accounts"]);
        assert_eq!(refs, ["3 - -> accounts"]);
        objects("SELECT café", &mut facts);
    }

    #[test]
    fn embedded_sql_in_string_literals_of_code() {
        let mut facts = Facts::default();
        facts.symbols.push(Symbol {
            kind: Some(SymKind::Fn),
            name: "load".into(),
            line: 1,
            end_line: 6,
            ..Symbol::default()
        });
        embedded_queries(
            "func load() {\n\tdb.Query(\"SELECT id FROM users WHERE id = $1\")\n\tdb.Exec(`-- name: Audit :exec\n\t\tINSERT INTO audit (id) VALUES (1)`)\n\tlog(\"select a seat from the menu\")\n}\n",
            None,
            &mut facts,
        );
        let (_, refs) = summary(&facts);
        assert_eq!(refs, ["2 load -> users", "4 load -> audit"]);
    }
}
