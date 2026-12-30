//! Types that a comment states in the form of YARD: `@param [Row] row`, `@return [Array<Row>]` in
//! front of a method or an `attr_reader`. They are inferred: nothing checks a comment.

use super::{Binding, Facts, FastMap, Scopes, Words, is_constant};

/// Classes of one comment that are kept.
const MOST_CLASSES: usize = 3;

/// The full-line comments of a file by their line.
#[derive(Default)]
pub(super) struct Comments<'t> {
    lines: FastMap<u32, &'t str>,
}

/// What a comment says about one method.
#[derive(Default)]
struct Documented {
    /// Type and name of each parameter.
    parameters: Vec<(String, String)>,
    result: Option<String>,
}

impl<'t> Comments<'t> {
    pub(super) fn add(&mut self, line: u32, text: &'t str) {
        self.lines.insert(line, text.trim_start_matches('#').trim());
    }

    pub(super) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// What the comment that ends in front of `line` states.
    fn above(&self, line: u32) -> Documented {
        const LONGEST: u32 = 200;
        let mut found = Documented::default();
        for line in (line.saturating_sub(LONGEST)..line).rev() {
            let Some(text) = self.lines.get(&line) else {
                break;
            };
            let Some(tag) = text.strip_prefix('@') else {
                continue;
            };
            let (word, rest) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
            let rest = rest.trim();
            match word {
                "param" => {
                    // `[Row] row` and `row [Row]`
                    let (name, written) = if rest.starts_with('[') {
                        let Some(end) = closing(rest) else { continue };
                        let name = rest[end + 1..].split_whitespace().next();
                        (name, &rest[1..end])
                    } else {
                        let (name, behind) =
                            rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                        let behind = behind.trim();
                        let Some(end) = closing(behind).filter(|_| behind.starts_with('[')) else {
                            continue;
                        };
                        (Some(name), &behind[1..end])
                    };
                    let name = name.unwrap_or_default().trim_start_matches(['*', '&']);
                    if !name.is_empty() {
                        found.parameters.push((written.to_owned(), name.to_owned()));
                    }
                }
                "return" if rest.starts_with('[') => {
                    found.result = closing(rest).map(|end| rest[1..end].to_owned());
                }
                _ => {}
            }
        }
        found
    }
}

/// The bracket that closes the one the text starts with.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    text.bytes().position(|byte| {
        match byte {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0
    })
}

/// The parts of a type between its commas outside of brackets.
fn parts(written: &str) -> Vec<&str> {
    let (mut found, mut depth, mut from) = (Vec::new(), 0_i32, 0);
    for (at, byte) in written.bytes().enumerate() {
        match byte {
            b'<' | b'{' | b'(' => depth += 1,
            b'>' | b'}' | b')' => depth -= 1,
            b',' if depth == 0 => {
                found.push(written[from..at].trim());
                from = at + 1;
            }
            _ => {}
        }
    }
    found.push(written[from..].trim());
    found
}

/// The classes that a type names, `Row&Page` for one of both; none for `nil`, `Boolean`, `#call`.
fn classes(written: &str) -> Option<String> {
    let named = |part: &&str| {
        is_constant(part)
            && !part.contains('#')
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | ':'))
            && !matches!(
                *part,
                "Bool"
                    | "Boolean"
                    | "Class"
                    | "FalseClass"
                    | "Module"
                    | "NilClass"
                    | "Object"
                    | "Proc"
                    | "TrueClass"
            )
    };
    let found: Vec<&str> = parts(written).into_iter().filter(named).collect();
    (1..=MOST_CLASSES)
        .contains(&found.len())
        .then(|| found.join("&"))
}

/// `Row` of `Array<Row>`.
fn items(written: &str) -> Option<String> {
    parts(written).into_iter().find_map(|part| {
        let (list, item) = part.strip_suffix('>')?.split_once('<')?;
        matches!(
            list,
            "Array" | "Set" | "Enumerable" | "Enumerator" | "Collection"
        )
        .then(|| classes(item))
        .flatten()
        .filter(|item| !item.contains('&'))
    })
}

/// What the comments of a file state.
#[derive(Default)]
pub(super) struct Stated {
    /// Parameters with a class.
    pub(super) parameters: Vec<Binding>,
    /// What a method gives back.
    pub(super) results: FastMap<u32, String>,
    /// Class, name and type of an `attr_reader`.
    pub(super) fields: Vec<(u32, String, String)>,
    /// The items of a list by the scope and the name of a parameter, or by the class and the name
    /// of a reader.
    pub(super) lists: Vec<(u32, String, String)>,
}

impl Words<'_> {
    pub(super) fn documented(
        &self,
        comments: &Comments<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Stated {
        let mut found = Stated::default();
        if comments.is_empty() {
            return found;
        }
        for at in 0..self.tokens.len() {
            let line = self.tokens[at].line;
            let start = self.tokens[at].start as usize;
            match self.at(at) {
                "def" if self.is_keyword(at) => {
                    let stated = comments.above(line);
                    let Some(method) = scopes.at(start) else {
                        continue;
                    };
                    let open = at + if self.at(at + 2) == "." { 4 } else { 2 };
                    let end = match self.at(open) {
                        "(" => self.behind(open).unwrap_or(open),
                        _ => self.line_end(open),
                    };
                    for (written, name) in stated.parameters {
                        let Some(token) = (open..end).find(|&at| self.at(at) == name) else {
                            continue;
                        };
                        if let Some(class) = classes(&written) {
                            let binding = self.binding(scopes, token, class, false, None);
                            found.parameters.push(binding);
                        } else if let Some(item) = items(&written) {
                            found.lists.push((method, name, item));
                        }
                    }
                    if let Some(class) = stated.result.as_deref().and_then(classes) {
                        found.results.insert(method, class);
                    }
                }
                "attr_reader" | "attr_accessor" if self.starts_statement(at) => {
                    let Some(written) = comments.above(line).result else {
                        continue;
                    };
                    let Some(class) = self.class_at(scopes, start, facts) else {
                        continue;
                    };
                    let mut name = at + 1 + usize::from(self.at(at + 1) == "(");
                    while self.at(name) == ":" && self.is_word(name + 1) {
                        let field = self.at(name + 1).to_owned();
                        if let Some(stated) = classes(&written) {
                            found.fields.push((class, field, stated));
                        } else if let Some(item) = items(&written) {
                            found.lists.push((class, field, item));
                        }
                        name += 2;
                        while matches!(self.at(name), "," | "\n") {
                            name += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }
}
