//! Apex of Salesforce: classes, interfaces, enumerations and triggers with their members, and per
//! use what is named with which arguments. An expression is written down as text; the resolver knows
//! the types of other files and gives each part its type (`crate::resolve::apex`). Names ignore case.

use super::found_refs::{self, Found};
use crate::domain::facts::{
    self, FLAG_DECLARATION, FLAG_ENTRY, FLAG_TEST, Facts, FieldName, Fields, NO_ARITY, Ref,
    RefKind, SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
use crate::extract::operators::Operators;

/// Longer expressions hold data; their type stays open.
const EXPRESSION_BYTES: usize = 600;
/// Statements and expressions inside each other.
const DEPTH: usize = 150;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Word,
    Number,
    Text,
    Sign,
    End,
}

#[derive(Clone, Copy, Debug)]
struct Token<'t> {
    kind: Kind,
    text: &'t str,
    start: usize,
    line: u32,
}

/// Signs of more than one letter, longer ones first.
static SIGNS: Operators = Operators::new(&[
    ">>>=", "===", "!==", ">>>", "<<=", ">>=", "?.", "??", "==", "!=", "<=", ">=", "&&", "||",
    "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "=>",
]);

/// A comment and the number of the token behind it.
type Comment<'t> = (usize, &'t str);

fn tokens(text: &str) -> (Vec<Token<'_>>, Vec<Comment<'_>>) {
    let bytes = text.as_bytes();
    let (mut tokens, mut comments) = (Vec::<Token>::new(), Vec::new());
    let (mut at, mut line) = (0, 1u32);
    let count = |from: usize, to: usize| {
        memchr::memchr_iter(b'\n', &bytes[from.min(bytes.len())..to.min(bytes.len())]).count()
            as u32
    };
    while let Some(&byte) = bytes.get(at) {
        let rest = &bytes[at..];
        let (kind, length) = if byte.is_ascii_whitespace() {
            line += u32::from(byte == b'\n');
            at += 1;
            continue;
        } else if rest.starts_with(b"//") {
            let end = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
            // Behind code on its line it belongs to that code.
            if tokens.last().is_none_or(|token| token.line != line) {
                comments.push((tokens.len(), &text[at..at + end]));
            }
            at += end;
            continue;
        } else if rest.starts_with(b"/*") {
            let end = memchr::memmem::find(&rest[2..], b"*/").map_or(rest.len(), |end| end + 4);
            if tokens.last().is_none_or(|token| token.line != line) {
                comments.push((tokens.len(), &text[at..at + end]));
            }
            line += count(at, at + end);
            at += end;
            continue;
        } else if rest.starts_with(b"'''") {
            let end = memchr::memmem::find(&rest[3..], b"'''").map_or(rest.len(), |end| end + 6);
            (Kind::Text, end)
        } else if byte == b'\'' {
            let mut end = 1;
            while let Some(&inside) = rest.get(end) {
                match inside {
                    b'\\' => end += 2,
                    b'\'' | b'\n' => break,
                    _ => end += 1,
                }
            }
            (Kind::Text, (end + 1).min(rest.len()))
        } else if byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80 {
            let end = rest
                .iter()
                .position(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80))
                .unwrap_or(rest.len());
            (Kind::Word, end)
        } else if byte.is_ascii_digit() {
            let mut end = 1;
            while let Some(&inside) = rest.get(end) {
                let dot = inside == b'.' && rest.get(end + 1).is_some_and(u8::is_ascii_digit);
                if !(inside.is_ascii_alphanumeric() || dot) {
                    break;
                }
                end += 1;
            }
            (Kind::Number, end)
        } else {
            let sign = SIGNS.first(rest);
            (Kind::Sign, sign.map_or(1, str::len))
        };
        // The end of a text can lie inside a letter of several bytes.
        let mut end = (at + length).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        tokens.push(Token {
            kind,
            text: &text[at..end],
            start: at,
            line,
        });
        line += count(at, end);
        at = end;
    }
    (tokens, comments)
}

pub(super) fn extract(text: &str) -> super::engine::Parsed {
    let (tokens, comments) = tokens(text);
    let mut reader = Reader {
        tokens,
        comments,
        at: 0,
        facts: Facts::default(),
        spans: Vec::new(),
        lines: Vec::new(),
        uses: Vec::new(),
        found: Vec::new(),
        class: Vec::new(),
        locals: Vec::new(),
        object: String::new(),
        depth: 0,
        end: Token {
            kind: Kind::End,
            text: "",
            start: text.len(),
            line: text.lines().count() as u32,
        },
    };
    reader.unit();
    let Reader {
        facts,
        spans,
        lines,
        uses,
        found,
        ..
    } = reader;
    let mut parsed = super::engine::Parsed {
        identities: vec![None; facts.symbols.len()],
        facts,
        spans,
        incomplete: false,
    };
    found_refs::add(text, found, &mut parsed);
    let mut identities = Vec::new();
    for (kind, lines) in [
        (SourceIdentityKind::ApexDeclarations, lines),
        (SourceIdentityKind::CallArguments, uses),
    ] {
        if !lines.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    identities.sort_by_key(crate::extract::order::identity_key);
    if !identities.is_empty() {
        parsed.facts.source_identities = Some(identities.into_boxed_slice());
    }
    parsed
}

struct Reader<'t> {
    tokens: Vec<Token<'t>>,
    comments: Vec<Comment<'t>>,
    at: usize,
    facts: Facts,
    spans: Vec<(usize, usize)>,
    lines: Vec<String>,
    uses: Vec<String>,
    found: Vec<Found>,
    /// The classes around, with their symbols.
    class: Vec<(String, u32)>,
    locals: Vec<(String, String)>,
    /// The object of the trigger around.
    object: String,
    depth: usize,
    end: Token<'t>,
}

const MODIFIERS: [&str; 16] = [
    "public",
    "private",
    "protected",
    "global",
    "static",
    "final",
    "virtual",
    "abstract",
    "override",
    "transient",
    "testmethod",
    "webservice",
    "with",
    "without",
    "inherited",
    "sharing",
];

#[derive(Default)]
struct Modifiers {
    words: Vec<String>,
    annotations: Vec<String>,
    /// First token of the declaration.
    first: usize,
}

impl Modifiers {
    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|modifier| modifier == word)
    }

    fn test(&self) -> bool {
        self.has("testmethod") || self.annotations.iter().any(|name| name == "istest")
    }
}

fn low(text: &str) -> String {
    text.to_ascii_lowercase()
}

impl<'t> Reader<'t> {
    fn peek(&self, ahead: usize) -> Token<'t> {
        self.tokens
            .get(self.at + ahead)
            .copied()
            .unwrap_or(self.end)
    }

    fn next(&mut self) -> Token<'t> {
        let token = self.peek(0);
        self.at += 1;
        token
    }

    fn is(&self, ahead: usize, text: &str) -> bool {
        let token = self.peek(ahead);
        token.kind != Kind::Text && token.text.eq_ignore_ascii_case(text)
    }

    fn take(&mut self, text: &str) -> bool {
        let found = self.is(0, text);
        self.at += usize::from(found);
        found
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    /// Passes the tokens up to the sign that closes the bracket at the current place.
    fn pass_brackets(&mut self) {
        let mut depth = 0usize;
        while !self.done() {
            let token = self.next();
            if token.kind != Kind::Sign {
                continue;
            }
            match token.text {
                "(" | "{" | "[" => depth += 1,
                ")" | "}" | "]" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn unit(&mut self) {
        while !self.done() {
            let before = self.at;
            let modifiers = self.modifiers();
            if self.is(0, "trigger") && self.is(2, "on") {
                self.trigger();
            } else if !self.type_declaration(&modifiers) && !self.script_method(&modifiers) {
                self.statement();
                self.at = self.at.max(before + 1);
            }
        }
    }

    /// `void load(Shop shop) { .. }` of a script.
    fn script_method(&mut self, modifiers: &Modifiers) -> bool {
        let place = self.at;
        const STATEMENTS: [&str; 10] = [
            "new", "return", "throw", "else", "insert", "update", "upsert", "delete", "undelete",
            "merge",
        ];
        let word = low(self.peek(0).text);
        if !STATEMENTS.contains(&word.as_str())
            && let Some(written) = self.type_name()
            && self.peek(0).kind == Kind::Word
            && self.is(1, "(")
        {
            self.type_use(place);
            let name = self.next();
            self.routine(modifiers, name, &written, false);
            return true;
        }
        self.at = place;
        false
    }

    fn modifiers(&mut self) -> Modifiers {
        let mut modifiers = Modifiers {
            first: self.at,
            ..Modifiers::default()
        };
        loop {
            if self.is(0, "@") && self.peek(1).kind == Kind::Word {
                modifiers.annotations.push(low(self.peek(1).text));
                self.at += 2;
                if self.is(0, "(") {
                    self.pass_brackets();
                }
                continue;
            }
            let word = low(self.peek(0).text);
            if self.peek(0).kind == Kind::Word && MODIFIERS.contains(&word.as_str()) {
                modifiers.words.push(word);
                self.at += 1;
                continue;
            }
            return modifiers;
        }
    }

    fn symbol(&mut self, kind: SymKind, name: Token<'t>, first: usize) -> u32 {
        let start = self.tokens.get(first).copied().unwrap_or(name);
        let parent = self.class.last().map(|(_, symbol)| *symbol);
        let owner = parent
            .filter(|_| kind == SymKind::Method)
            .map(|parent| self.facts.symbols[parent as usize].name)
            .unwrap_or_default();
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.text.into(),
            parent,
            owner,
            line: name.line,
            end_line: name.line,
            exported: true,
            ..Symbol::default()
        });
        self.spans.push((start.start, name.start + name.text.len()));
        (self.facts.symbols.len() - 1) as u32
    }

    /// The first sentence of the comments in front of a token, or of their `@description`.
    fn documentation(&self, first: usize) -> Box<str> {
        let from = self.comments.partition_point(|&(token, _)| token < first);
        let lines: Vec<String> = self.comments[from..]
            .iter()
            .take_while(|&&(token, _)| token == first)
            .map(|(_, comment)| super::engine::strip_comment(comment))
            .collect();
        let text = lines.join(" ");
        let text = match text.split_once("@description") {
            Some((_, text)) => text,
            None => &text,
        };
        let end = text.find(" @").unwrap_or(text.len());
        facts::first_sentence(text[..end].trim()).into()
    }

    /// Ends a declaration behind the last token read and writes its head down.
    fn close(&mut self, symbol: u32, first: usize, head: usize) {
        let last = self
            .tokens
            .get(self.at.saturating_sub(1))
            .copied()
            .unwrap_or(self.end);
        let words: Vec<&str> = self.tokens[first.min(head)..head.min(self.tokens.len())]
            .iter()
            .map(|token| token.text)
            .collect();
        let documentation = self.documentation(first);
        let stored = &mut self.facts.symbols[symbol as usize];
        stored.doc = documentation;
        stored.end_line = last.line.max(stored.line);
        stored.signature = facts::clip(&joined(&words), 160).into();
        self.spans[symbol as usize].1 = last.start + last.text.len();
    }

    fn path(&self) -> &str {
        self.class.last().map_or("", |(path, _)| path.as_str())
    }

    fn type_declaration(&mut self, modifiers: &Modifiers) -> bool {
        let word = low(self.peek(0).text);
        let kind = match word.as_str() {
            "class" => SymKind::Class,
            "interface" => SymKind::Iface,
            "enum" => SymKind::Enum,
            _ => return false,
        };
        if self.peek(1).kind != Kind::Word || self.depth >= DEPTH {
            return false;
        }
        self.at += 1;
        let name = self.next();
        let symbol = self.symbol(kind, name, modifiers.first);
        let parent_test = self
            .class
            .last()
            .is_some_and(|(_, parent)| self.facts.symbols[*parent as usize].flags & FLAG_TEST != 0);
        let test = modifiers.test() || parent_test;
        if test {
            self.facts.symbols[symbol as usize].flags |= FLAG_TEST;
        }
        let path = if self.path().is_empty() {
            low(name.text)
        } else {
            format!("{}.{}", self.path(), low(name.text))
        };
        let mut supertypes = Vec::new();
        let mut base = String::new();
        self.class.push((path.clone(), symbol));
        loop {
            let extends = self.take("extends");
            if !extends && !self.take("implements") {
                break;
            }
            loop {
                let (place, start) = (self.peek(0), self.at);
                let Some(written) = self.type_name() else {
                    break;
                };
                self.supertype(symbol, place, &written);
                // `implements Iterable<Row>` uses the row.
                let end = self.at;
                if let Some(inside) = (start..end).find(|&at| self.tokens[at].text == "<") {
                    self.type_use(inside);
                }
                if extends && kind == SymKind::Class {
                    base.clone_from(&written);
                }
                supertypes.push(written);
                if !self.take(",") {
                    break;
                }
            }
        }
        let head = self.at;
        let mark = match kind {
            SymKind::Iface => "interface",
            SymKind::Enum => "enum",
            _ => "class",
        };
        self.lines.push(format!(
            "C\t{path}\t{}\t{mark}\t{}\t{}",
            name.line,
            supertypes.join(";"),
            base
        ));
        if self.take("{") {
            self.depth += 1;
            if kind == SymKind::Enum {
                self.values(&path);
            } else {
                self.members(kind == SymKind::Iface);
            }
            self.depth -= 1;
        }
        self.class.pop();
        self.close(symbol, modifiers.first, head);
        true
    }

    fn supertype(&mut self, symbol: u32, place: Token<'t>, written: &str) {
        self.uses
            .push(format!("{}\t{}\tt\t{written}", place.start, self.path()));
        let name = written.split('<').next().unwrap_or(written);
        self.facts.refs.push(Ref {
            kind: RefKind::Inherit,
            name: name.rsplit('.').next().unwrap_or(name).into(),
            qualifier: None,
            scope: Some(symbol),
            line: place.line,
            byte: place.start as u32,
            arity: NO_ARITY,
        });
    }

    fn values(&mut self, path: &str) {
        while !self.done() && !self.take("}") {
            let value = self.next();
            if value.kind == Kind::Word {
                let symbol = self.symbol(SymKind::Const, value, self.at - 1);
                self.close(symbol, self.at - 1, self.at);
                self.lines
                    .push(format!("E\t{path}\t{}\t{}", low(value.text), value.line));
            }
        }
    }

    /// A type as text without blanks: `List<Account>`, `Map<Id,Shop.Row>`. `Account[]` is a list.
    fn type_name(&mut self) -> Option<String> {
        if self.peek(0).kind != Kind::Word || self.depth >= DEPTH {
            return None;
        }
        self.depth += 1;
        let name = self.type_path();
        self.depth -= 1;
        name
    }

    fn type_path(&mut self) -> Option<String> {
        let mut name = low(self.next().text);
        while self.is(0, ".") && self.peek(1).kind == Kind::Word {
            self.at += 1;
            name.push('.');
            name.push_str(&low(self.next().text));
        }
        if self.is(0, "<") {
            let start = self.at;
            self.at += 1;
            let mut inside = Vec::new();
            loop {
                let Some(argument) = self.type_name() else {
                    self.at = start;
                    return Some(name);
                };
                inside.push(argument);
                if !self.take(",") {
                    break;
                }
            }
            // `Map<Id, List<Row>>` ends with one sign for both.
            let close = self.peek(0);
            if close.kind == Kind::Sign && close.text.starts_with('>') {
                if close.text.len() > 1 {
                    let token = &mut self.tokens[self.at];
                    token.text = &token.text[1..];
                    token.start += 1;
                } else {
                    self.at += 1;
                }
                name = format!("{name}<{}>", inside.join(","));
            } else {
                self.at = start;
                return Some(name);
            }
        }
        while self.is(0, "[") && self.is(1, "]") {
            self.at += 2;
            name = format!("list<{name}>");
        }
        Some(name)
    }

    fn members(&mut self, interface: bool) {
        while !self.done() && !self.take("}") {
            let before = self.at;
            let modifiers = self.modifiers();
            if self.is(0, "{") {
                // `static { .. }`
                self.block();
            } else if !self.type_declaration(&modifiers) {
                self.member(&modifiers, interface);
            }
            if self.at <= before {
                self.at = before + 1;
            }
        }
    }

    fn member(&mut self, modifiers: &Modifiers, interface: bool) {
        let place = self.at;
        let Some(written) = self.type_name() else {
            self.at += 1;
            return;
        };
        let own = self
            .path()
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_owned();
        if self.is(0, "(") && written == own {
            self.routine(modifiers, self.tokens[place], "", false);
            return;
        }
        if self.peek(0).kind != Kind::Word {
            return;
        }
        self.type_use(place);
        let name = self.next();
        if self.is(0, "(") {
            self.routine(modifiers, name, &written, interface);
            return;
        }
        self.field(modifiers, name, &written);
    }

    fn routine(&mut self, modifiers: &Modifiers, name: Token<'t>, result: &str, interface: bool) {
        let first = modifiers.first;
        let kind = if self.class.is_empty() {
            SymKind::Fn
        } else {
            SymKind::Method
        };
        let symbol = self.symbol(kind, name, first);
        let locals = self.locals.len();
        let mut parameters = Vec::new();
        self.at += 1;
        while !self.done() && !self.take(")") {
            let before = self.at;
            self.modifiers();
            let place = self.at;
            if let Some(written) = self.type_name()
                && self.peek(0).kind == Kind::Word
            {
                self.type_use(place);
                let parameter = self.next();
                self.locals.push((low(parameter.text), written.clone()));
                parameters.push(written);
            }
            self.take(",");
            if self.at <= before {
                self.at = before + 1;
            }
        }
        let head = self.at;
        let class_test = self
            .class
            .last()
            .is_some_and(|(_, class)| self.facts.symbols[*class as usize].flags & FLAG_TEST != 0);
        if modifiers.test() || class_test {
            self.facts.symbols[symbol as usize].flags |= FLAG_TEST;
        }
        let written = self.is(0, "{");
        if !written {
            self.facts.symbols[symbol as usize].flags |= FLAG_DECLARATION;
        }
        let marks: Vec<&str> = ["static", "virtual", "abstract", "override"]
            .into_iter()
            .filter(|mark| modifiers.has(mark))
            .chain((interface || !written).then_some("open"))
            .chain(
                modifiers
                    .annotations
                    .iter()
                    .any(|name| name == "invocablemethod")
                    .then_some("invocable"),
            )
            .collect();
        self.lines.push(format!(
            "M\t{}\t{}\t{}\t{result}\t{}\t{}",
            self.path(),
            low(name.text),
            name.line,
            parameters.join(";"),
            marks.join(",")
        ));
        if written {
            self.block();
        } else {
            self.take(";");
        }
        self.locals.truncate(locals);
        self.close(symbol, first, head);
    }

    /// `Integer a = 1, b;` and `Shop shop { get; private set; }`
    fn field(&mut self, modifiers: &Modifiers, name: Token<'t>, written: &str) {
        let constant = modifiers.has("static") && modifiers.has("final");
        let kind = if constant {
            SymKind::Const
        } else {
            SymKind::Var
        };
        let mut name = name;
        let owner = self.class.last().map(|(_, symbol)| *symbol);
        loop {
            let symbol = self.symbol(kind, name, modifiers.first);
            self.lines.push(format!(
                "V\t{}\t{}\t{}\t{written}\t{}",
                self.path(),
                low(name.text),
                name.line,
                if modifiers.has("static") {
                    "static"
                } else {
                    ""
                }
            ));
            if let Some(owner) = owner {
                let known = self
                    .facts
                    .fields
                    .iter()
                    .position(|fields| fields.owner == owner);
                let at = known.unwrap_or_else(|| {
                    self.facts.fields.push(Fields {
                        owner,
                        names: Vec::new(),
                        types: Vec::new(),
                    });
                    self.facts.fields.len() - 1
                });
                let fields = &mut self.facts.fields[at];
                fields.names.push(FieldName::Text(name.text.to_owned()));
                fields.types.push(written.to_owned());
            }
            let head = self.at;
            if self.is(0, "{") {
                self.accessors();
            } else if self.take("=") {
                self.expression();
            }
            self.close(symbol, modifiers.first, head);
            if self.take(",") && self.peek(0).kind == Kind::Word {
                name = self.next();
                continue;
            }
            self.take(";");
            return;
        }
    }

    /// `{ get { return a; } private set; }`
    fn accessors(&mut self) {
        self.at += 1;
        while !self.done() && !self.take("}") {
            self.modifiers();
            let sets = self.is(0, "set");
            self.at += 1;
            if self.is(0, "{") {
                let locals = self.locals.len();
                if sets {
                    self.locals.push(("value".to_owned(), "?".to_owned()));
                }
                self.block();
                self.locals.truncate(locals);
            }
        }
    }

    /// `trigger ShelfTrigger on Shelf__c (before insert, after update) { .. }`
    fn trigger(&mut self) {
        let first = self.at;
        self.at += 1;
        let name = self.next();
        self.at += 1;
        let object = self.next();
        let symbol = self.symbol(SymKind::Fn, name, first);
        self.facts.symbols[symbol as usize].flags |= FLAG_ENTRY;
        self.note(object, "o", object.text, &[], RefKind::Path);
        let mut events = Vec::new();
        if self.take("(") {
            while !self.done() && !self.take(")") {
                let word = low(self.next().text);
                if !matches!(word.as_str(), "before" | "after" | ",") {
                    events.push(word);
                }
            }
        }
        let head = self.at;
        self.lines.push(format!(
            "G\t{}\t{}\t{}\t{}",
            low(name.text),
            name.line,
            low(object.text),
            events.join(",")
        ));
        if self.is(0, "{") {
            self.object = low(object.text);
            self.block();
            self.object.clear();
        }
        self.close(symbol, first, head);
    }

    // Statements

    fn block(&mut self) {
        let locals = self.locals.len();
        self.at += 1;
        if self.depth >= DEPTH {
            self.at -= 1;
            self.pass_brackets();
            return;
        }
        self.depth += 1;
        while !self.done() && !self.take("}") {
            let before = self.at;
            self.statement();
            if self.at <= before {
                self.at = before + 1;
            }
        }
        self.depth -= 1;
        self.locals.truncate(locals);
    }

    fn body(&mut self) {
        if self.is(0, "{") {
            self.block();
        } else if self.depth < DEPTH {
            self.depth += 1;
            let locals = self.locals.len();
            self.statement();
            self.locals.truncate(locals);
            self.depth -= 1;
        } else {
            self.at += 1;
        }
    }

    fn statement(&mut self) {
        let token = self.peek(0);
        if token.text == ";" {
            self.at += 1;
            return;
        }
        if token.text == "{" {
            return self.block();
        }
        let word = if token.kind == Kind::Word {
            low(token.text)
        } else {
            String::new()
        };
        match word.as_str() {
            "if" | "while" => {
                self.at += 1;
                self.brackets();
                self.body();
                if word == "if" && self.take("else") {
                    self.body();
                }
            }
            "do" => {
                self.at += 1;
                self.body();
                if self.take("while") {
                    self.brackets();
                }
                self.take(";");
            }
            "for" => self.loops(),
            "try" | "finally" | "else" => {
                self.at += 1;
                self.body();
            }
            "catch" => {
                self.at += 1;
                let locals = self.locals.len();
                if self.take("(") {
                    self.declaration();
                    self.take(")");
                }
                self.body();
                self.locals.truncate(locals);
            }
            "switch" if self.is(1, "on") => self.switch(),
            "return" | "throw" => {
                self.at += 1;
                if !self.is(0, ";") {
                    self.expression();
                }
                self.take(";");
            }
            "break" | "continue" => {
                self.at += 1;
                self.take(";");
            }
            "insert" | "update" | "upsert" | "delete" | "undelete" | "merge"
                if !matches!(self.peek(1).text, "=" | "." | ";" | "[" | "?.")
                    || self.is(1, "[") && (self.is(2, "select") || self.is(2, "find")) =>
            {
                self.at += 1;
                // `insert as user rows`
                if self.take("as") {
                    self.at += 1;
                }
                let rows = self.expression();
                self.note(token, "d", &rows, &[], RefKind::Call);
                // The rows behind the word are written, whoever listens to it.
                let object = Token {
                    text: "rows",
                    start: token.start + 1,
                    ..token
                };
                self.note(object, "w", &rows, &[], RefKind::Query);
                while !self.done() && !self.is(0, ";") && !self.is(0, "}") {
                    let before = self.at;
                    self.expression();
                    self.at = self.at.max(before + 1);
                }
                self.take(";");
            }
            _ => {
                if !self.declaration() {
                    self.expression();
                    // `System.runAs(user) { .. }`
                    if self.is(0, "{") {
                        return self.block();
                    }
                }
                self.take(";");
            }
        }
    }

    fn brackets(&mut self) {
        if self.take("(") {
            self.expression();
            self.take(")");
        }
    }

    /// `Shop shop = load(), other;` if it is one.
    fn declaration(&mut self) -> bool {
        let start = self.at;
        self.modifiers();
        let place = self.at;
        let written = self.type_name();
        let names = self.peek(0).kind == Kind::Word
            && matches!(self.peek(1).text, "=" | ";" | "," | ":" | ")")
            && !self.is(0, "instanceof");
        let Some(written) = written.filter(|_| names) else {
            // A generic bracket can have been shortened; the text of it stays the same.
            self.at = start;
            return false;
        };
        self.type_use(place);
        loop {
            let name = self.next();
            if self.take("=") {
                self.expression();
            }
            self.locals.push((low(name.text), written.clone()));
            if !(self.is(0, ",") && self.peek(1).kind == Kind::Word) {
                return true;
            }
            self.at += 1;
        }
    }

    fn loops(&mut self) {
        self.at += 1;
        let locals = self.locals.len();
        if self.take("(") {
            if !self.is(0, ";") && !self.declaration() {
                self.expression();
            }
            // `for (Row row : rows)` or `for (a; b; c)`
            while !self.done() && !self.take(")") {
                let before = self.at;
                if !(self.take(":") || self.take(";") || self.take(",")) {
                    self.expression();
                }
                self.at = self.at.max(before + 1);
            }
        }
        self.body();
        self.locals.truncate(locals);
    }

    /// `switch on row { when A, B { } when Shop shop { } when else { } }`
    fn switch(&mut self) {
        self.at += 2;
        let value = self.expression();
        if !self.take("{") {
            return;
        }
        while !self.done() && !self.take("}") {
            if !self.take("when") {
                self.at += 1;
                continue;
            }
            let locals = self.locals.len();
            if !self.take("else") && !self.declared_case() {
                loop {
                    let token = self.peek(0);
                    if token.kind == Kind::Word && !self.is(0, "null") && !self.is(1, ".") {
                        // `when OPEN` names a value of the type in question.
                        self.at += 1;
                        let callee = format!("(. (@ {value}) {})", low(token.text));
                        self.note(token, "v", &callee, &[], RefKind::Value);
                    } else {
                        self.expression();
                    }
                    if !self.take(",") {
                        break;
                    }
                }
            }
            if self.is(0, "{") {
                self.block();
            }
            self.locals.truncate(locals);
        }
    }

    fn declared_case(&mut self) -> bool {
        let start = self.at;
        if let Some(written) = self.type_name()
            && self.peek(0).kind == Kind::Word
            && self.is(1, "{")
        {
            self.type_use(start);
            let name = self.next();
            self.locals.push((low(name.text), written));
            return true;
        }
        self.at = start;
        false
    }

    // Uses

    fn note(
        &mut self,
        place: Token<'t>,
        mode: &str,
        callee: &str,
        arguments: &[String],
        kind: RefKind,
    ) {
        let mut line = format!("{}\t{}\t{mode}\t{callee}", place.start, self.path());
        for argument in arguments {
            line.push('\t');
            line.push_str(argument);
        }
        self.uses.push(line);
        self.found.push(Found {
            byte: place.start as u32,
            name: place.text.to_owned(),
            qualifier: (mode == "w").then(|| "w".to_owned()),
            kind,
        });
    }

    /// The names of a type that is written at a place.
    fn type_use(&mut self, place: usize) {
        let end = self.at;
        let mut at = place;
        while at < end {
            let token = self.tokens[at];
            if token.kind != Kind::Word {
                at += 1;
                continue;
            }
            let mut last = token;
            let mut path = low(token.text);
            while at + 2 < end
                && self.tokens[at + 1].text == "."
                && self.tokens[at + 2].kind == Kind::Word
            {
                last = self.tokens[at + 2];
                path = format!("{path}.{}", low(last.text));
                at += 2;
            }
            if !PLATFORM.contains(&path.as_str()) {
                self.note(last, "t", &path, &[], RefKind::Type);
            }
            at += 1;
        }
    }

    fn variable(&self, name: &str) -> Option<&str> {
        self.locals
            .iter()
            .rev()
            .find(|(local, _)| local == name)
            .map(|(_, written)| written.as_str())
    }

    // Expressions: each returns the text of its type.

    fn expression(&mut self) -> String {
        if self.depth >= DEPTH {
            self.at += 1;
            return "?".to_owned();
        }
        self.depth += 1;
        let mut value = self.operand();
        loop {
            let token = self.peek(0);
            if token.kind == Kind::Word && self.is(0, "instanceof") {
                self.at += 1;
                let place = self.at;
                if self.type_name().is_some() {
                    self.type_use(place);
                }
                value = ":boolean".to_owned();
                continue;
            }
            if token.kind != Kind::Sign {
                break;
            }
            let twice = matches!(token.text, "<" | ">")
                && self.peek(1).text == token.text
                && self.peek(1).start == token.start + 1;
            match token.text {
                _ if twice => {
                    // `a << 2`, `a >> 2`
                    self.at += 2;
                    let other = self.operand();
                    value = format!("(+ {value} {other})");
                }
                "?" => {
                    self.at += 1;
                    let one = self.expression();
                    self.take(":");
                    let two = self.expression();
                    value = format!("(? {one} {two})");
                }
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="
                | ">>>=" => {
                    self.at += 1;
                    self.expression();
                }
                "&&" | "||" | "==" | "!=" | "===" | "!==" | "<" | ">" | "<=" | ">=" => {
                    self.at += 1;
                    self.operand();
                    value = ":boolean".to_owned();
                }
                "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | ">>>" => {
                    self.at += 1;
                    let other = self.operand();
                    // Comparisons before it bind less than the sum behind them.
                    if value != ":boolean" {
                        value = format!("(+ {value} {other})");
                    }
                }
                "??" => {
                    self.at += 1;
                    self.operand();
                }
                _ => break,
            }
            if value.len() > EXPRESSION_BYTES {
                value = "?".to_owned();
            }
        }
        self.depth -= 1;
        value
    }

    /// A cast, a value with its members, or a sign in front of one.
    fn operand(&mut self) -> String {
        let token = self.peek(0);
        if token.kind == Kind::Sign {
            match token.text {
                "!" => {
                    self.at += 1;
                    self.nested();
                    return ":boolean".to_owned();
                }
                "-" | "+" | "~" | "++" | "--" => {
                    self.at += 1;
                    return self.nested();
                }
                "(" => {
                    if let Some(written) = self.cast() {
                        self.nested();
                        return format!("~:{written}");
                    }
                }
                _ => {}
            }
        }
        let value = self.primary();
        self.members_of(value)
    }

    fn nested(&mut self) -> String {
        if self.depth >= DEPTH {
            self.at += 1;
            return "?".to_owned();
        }
        self.depth += 1;
        let value = self.operand();
        self.depth -= 1;
        value
    }

    /// `(Shop) row`: a type in brackets with a value behind it.
    fn cast(&mut self) -> Option<String> {
        let start = self.at;
        self.at += 1;
        let place = self.at;
        if let Some(written) = self.type_name()
            && self.take(")")
        {
            let behind = self.peek(0);
            let value = match behind.kind {
                Kind::Word => !self.is(0, "instanceof"),
                Kind::Number | Kind::Text => true,
                Kind::Sign => matches!(behind.text, "(" | "[" | "!" | "~"),
                Kind::End => false,
            };
            if value {
                let end = self.at;
                self.at = end - 1;
                self.type_use(place);
                self.at = end;
                return Some(written);
            }
        }
        self.at = start;
        None
    }

    fn arguments(&mut self, close: &str, created: &str) -> Vec<String> {
        let mut arguments = Vec::new();
        while !self.done() && !self.take(close) {
            let before = self.at;
            // `new Account(Name = 'x')` sets fields.
            if self.peek(0).kind == Kind::Word && self.is(1, "=") {
                let field = self.peek(0);
                if !created.is_empty() {
                    let path = format!("{created}.{}", low(field.text));
                    self.note(field, "k", &path, &[], RefKind::Value);
                }
                self.at += 2;
            }
            let value = self.expression();
            arguments.push(if value.len() > EXPRESSION_BYTES {
                "?".to_owned()
            } else {
                value
            });
            if self.take("=>") {
                self.expression();
            }
            self.take(",");
            if self.at <= before {
                self.at = before + 1;
            }
        }
        arguments
    }

    fn primary(&mut self) -> String {
        let token = self.next();
        match token.kind {
            Kind::Number => match token.text.as_bytes().last() {
                Some(b'l' | b'L') => ":long",
                Some(b'd' | b'D') => ":double",
                _ if token.text.contains('.') => ":decimal",
                _ => ":integer",
            }
            .to_owned(),
            Kind::Text => ":string".to_owned(),
            Kind::Sign if token.text == "(" => {
                let value = self.expression();
                self.take(")");
                value
            }
            Kind::Sign if token.text == "[" => self.query(),
            Kind::Word => self.name(token),
            _ => {
                // A sign that starts nothing is left to whoever waits for it.
                self.at -= 1;
                "?".to_owned()
            }
        }
    }

    fn name(&mut self, token: Token<'t>) -> String {
        let name = low(token.text);
        match name.as_str() {
            "null" => return "#null".to_owned(),
            "true" | "false" => return ":boolean".to_owned(),
            "new" => return self.created(),
            "this" | "super" if self.is(0, "(") => {
                self.at += 1;
                let arguments = self.arguments(")", "");
                self.note(token, "f", &name, &arguments, RefKind::Call);
                return "?".to_owned();
            }
            _ => {}
        }
        // `Shop.Row.class` names the type alone.
        let mut parts = 0;
        let mut literal = false;
        while !literal && self.is(parts, ".") && self.peek(parts + 1).kind == Kind::Word {
            parts += 2;
            literal = self.is(parts - 1, "class");
        }
        if literal {
            let start = self.at - 1;
            self.at += parts - 2;
            self.type_use(start);
            self.at += 2;
            return ":type".to_owned();
        }
        // `List<Row>.class`
        if self.is(0, "<") {
            let start = self.at - 1;
            let end = self.at;
            self.at = start;
            if let Some(written) = self.type_name()
                && written.contains('<')
                && self.is(0, ".")
            {
                self.type_use(start);
                return format!("={written}");
            }
            self.at = end;
        }
        if self.is(0, "(") {
            self.at += 1;
            let arguments = self.arguments(")", "");
            self.note(token, "f", &name, &arguments, RefKind::Call);
            return called(&name, &arguments);
        }
        if let Some(written) = self.variable(&name) {
            return format!("~{name}:{written}");
        }
        if !matches!(name.as_str(), "this" | "super") {
            // `Shop.open()` means the class even if a field has the name `shop`.
            let member = self.peek(1);
            let member = (self.is(0, ".") && member.kind == Kind::Word).then(|| low(member.text));
            let member: Vec<String> = member.into_iter().collect();
            self.note(token, "v", &name, &member, RefKind::Value);
        }
        name
    }

    /// `new Shop(1)`, `new List<Row>{ a }`, `new Row[3]`
    fn created(&mut self) -> String {
        let place = self.at;
        let Some(written) = self.type_name() else {
            return "?".to_owned();
        };
        let last = self.tokens[place..self.at]
            .iter()
            .rev()
            .find(|token| token.kind == Kind::Word)
            .copied()
            .unwrap_or(self.end);
        if self.take("(") {
            let arguments = self.arguments(")", &written);
            if written.contains('<') {
                let end = self.at;
                self.type_use_until(place, end);
            } else {
                self.note(last, "n", &written, &arguments, RefKind::Call);
            }
            return format!(":{written}");
        }
        self.type_use(place);
        if self.take("[") {
            self.expression();
            self.take("]");
            if self.take("{") {
                self.arguments("}", "");
            }
            return format!(":list<{written}>");
        }
        if self.take("{") {
            self.arguments("}", "");
        }
        format!(":{written}")
    }

    /// The names of a type in front of arguments that are read already.
    fn type_use_until(&mut self, place: usize, end: usize) {
        let mut at = place;
        while self.tokens.get(at).is_some_and(|token| token.text != "(") {
            at += 1;
        }
        self.at = at;
        self.type_use(place);
        self.at = end;
    }

    fn members_of(&mut self, value: String) -> String {
        let mut value = value;
        loop {
            let token = self.peek(0);
            if token.kind != Kind::Sign {
                return value;
            }
            match token.text {
                "." | "?." => {
                    self.at += 1;
                    let name = self.next();
                    if name.kind != Kind::Word {
                        self.at -= 1;
                        return "?".to_owned();
                    }
                    let member = low(name.text);
                    if value == "trigger" && !self.object.is_empty() {
                        let object = &self.object;
                        value = match member.as_str() {
                            "new" | "old" => format!(":list<{object}>"),
                            "newmap" | "oldmap" => format!(":map<id,{object}>"),
                            "size" => ":integer".to_owned(),
                            "operationtype" => ":triggeroperation".to_owned(),
                            _ => ":boolean".to_owned(),
                        };
                        continue;
                    }
                    let callee = format!("(. {value} {member})");
                    if self.take("(") {
                        let arguments = self.arguments(")", "");
                        self.note(name, "f", &callee, &arguments, RefKind::Call);
                        let verb = member
                            .trim_end_matches("immediate")
                            .trim_end_matches("async");
                        if value == "database"
                            && let Some(rows) = arguments.first()
                            && matches!(
                                verb,
                                "insert" | "update" | "upsert" | "delete" | "undelete" | "merge"
                            )
                        {
                            let object = Token {
                                text: "rows",
                                start: name.start + 1,
                                ..name
                            };
                            let of = ["database".to_owned()];
                            self.note(object, "w", rows, &of, RefKind::Query);
                        }
                        value = called(&callee, &arguments);
                    } else {
                        self.note(name, "v", &callee, &[], RefKind::Value);
                        value = callee;
                    }
                }
                "[" => {
                    self.at += 1;
                    self.expression();
                    self.take("]");
                    value = format!("([ {value})");
                }
                "++" | "--" => self.at += 1,
                _ => return value,
            }
            if value.len() > EXPRESSION_BYTES {
                value = "?".to_owned();
            }
        }
    }

    /// `[SELECT Id, (SELECT Id FROM Lines__r) FROM Shelf__c WHERE Id = :id]` and `[FIND ..]`
    fn query(&mut self) -> String {
        if !(self.is(0, "select") || self.is(0, "find")) {
            let value = self.expression();
            self.take("]");
            return value;
        }
        let find = self.is(0, "find");
        // One entry per `SELECT` or object behind `RETURNING`.
        let mut selects: Vec<Select<'t>> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let (mut brackets, mut squares) = (0usize, 0usize);
        let (mut counts, mut groups, mut returning) = (false, false, false);
        // `TYPEOF What WHEN Shelf__c THEN State__c END`
        let mut when: Option<String> = None;
        while !self.done() {
            let token = self.next();
            let word = if token.kind == Kind::Word {
                low(token.text)
            } else {
                String::new()
            };
            match (token.text, word.as_str()) {
                ("(", _) => brackets += 1,
                (")", _) => {
                    brackets = brackets.saturating_sub(1);
                    open.retain(|&at| selects[at].brackets <= brackets);
                }
                ("[", _) => squares += 1,
                ("]", _) if squares == 0 => break,
                ("]", _) => squares -= 1,
                (":", _) => {
                    self.nested();
                }
                (_, "select") => {
                    selects.push(Select {
                        around: open.last().copied(),
                        brackets,
                        ..Select::default()
                    });
                    open.push(selects.len() - 1);
                }
                (_, "from") if self.peek(0).kind == Kind::Word => {
                    let object = self.next();
                    self.at += usize::from(self.is(0, "as"));
                    let alias = low(self.peek(0).text);
                    let named =
                        self.peek(0).kind == Kind::Word && !CLAUSES.contains(&alias.as_str());
                    if let Some(&at) = open.last() {
                        selects[at].object = Some(object);
                        if named {
                            self.at += 1;
                            selects[at].alias = alias;
                        }
                    }
                }
                (_, "returning") if find => returning = true,
                (_, "when") if self.peek(0).kind == Kind::Word => {
                    let object = self.next();
                    self.note(object, "o", &low(object.text), &[], RefKind::Query);
                    when = Some(low(object.text));
                }
                (_, "then") => {}
                (_, "else" | "end") => when = None,
                (_, "count" | "count_distinct" | "sum" | "avg" | "min" | "max")
                    if self.is(0, "(") && brackets == 0 =>
                {
                    if word == "count" && self.is(1, ")") {
                        counts = true;
                    } else {
                        groups = true;
                    }
                }
                (_, "group") if brackets == 0 && self.is(0, "by") => groups = true,
                (_, word) if !word.is_empty() && returning && open.is_empty() => {
                    selects.push(Select {
                        brackets: brackets + 1,
                        object: Some(token),
                        ..Select::default()
                    });
                    if self.take("(") {
                        brackets += 1;
                        open.push(selects.len() - 1);
                    }
                }
                (_, word) if !word.is_empty() => {
                    let mut path = word.to_owned();
                    let mut last = token;
                    loop {
                        // `Parent__r.Name` reads the field `Parent__c`. Standard fields are
                        // described only where a project changes them.
                        if let Some(&at) = open.last()
                            && path.ends_with(['c', 'r'])
                            && path[..path.len() - 1].ends_with("__")
                        {
                            selects[at].fields.push((last, path.clone(), when.clone()));
                        }
                        if !(self.is(0, ".") && self.peek(1).kind == Kind::Word) {
                            break;
                        }
                        self.at += 1;
                        last = self.next();
                        path.push('.');
                        path.push_str(&low(last.text));
                    }
                }
                _ => {}
            }
        }
        let mut objects: Vec<String> = Vec::new();
        for select in &selects {
            let name = select
                .object
                .map_or(String::new(), |object| low(object.text));
            // `(SELECT Id FROM Lines__r)` reads a relationship of the object around.
            let path = match select
                .around
                .and_then(|around| selects[around].object.map(|object| low(object.text)))
            {
                Some(around) => format!("{around}/{name}"),
                None => name,
            };
            if let Some(object) = select.object {
                self.note(object, "o", &path, &[], RefKind::Query);
            }
            for (field, names, when) in &select.fields {
                let own = names
                    .split_once('.')
                    .filter(|(first, _)| !select.alias.is_empty() && *first == select.alias);
                let names = own.map_or(names.as_str(), |(_, names)| names);
                let object = when.as_ref().unwrap_or(&path);
                self.note(
                    *field,
                    "k",
                    &format!("{object}.{names}"),
                    &[],
                    RefKind::Value,
                );
            }
            objects.push(path);
        }
        match objects.into_iter().next() {
            _ if find => ":list<list<sobject>>".to_owned(),
            _ if groups => ":query<aggregateresult>".to_owned(),
            _ if counts => ":integer".to_owned(),
            Some(object) if !object.is_empty() => format!(":query<{object}>"),
            _ => "?".to_owned(),
        }
    }
}

/// Words behind the object of a query that are no alias.
const CLAUSES: [&str; 14] = [
    "where", "order", "limit", "group", "having", "with", "for", "using", "offset", "all",
    "update", "and", "or", "from",
];

#[derive(Default)]
struct Select<'t> {
    around: Option<usize>,
    brackets: usize,
    object: Option<Token<'t>>,
    alias: String,
    /// The name, its path and the object of a `WHEN` around it.
    fields: Vec<(Token<'t>, String, Option<String>)>,
}

fn called(callee: &str, arguments: &[String]) -> String {
    let mut text = format!("(c {callee}");
    for argument in arguments {
        text.push(' ');
        text.push_str(argument);
    }
    text.push(')');
    if text.len() > EXPRESSION_BYTES {
        "?".to_owned()
    } else {
        text
    }
}

/// The words of a declaration as one line.
fn joined(words: &[&str]) -> String {
    let mut text = String::new();
    for word in words {
        let tight = matches!(*word, "(" | ")" | "," | ";" | "." | "<" | ">" | "[" | "]")
            || text.ends_with(['(', '.', '<', '@', '[']);
        if !text.is_empty() && !tight {
            text.push(' ');
        }
        text.push_str(word);
    }
    text
}

/// Types that no source declares.
const PLATFORM: [&str; 22] = [
    "void",
    "string",
    "integer",
    "long",
    "double",
    "decimal",
    "boolean",
    "id",
    "date",
    "datetime",
    "time",
    "blob",
    "object",
    "sobject",
    "list",
    "set",
    "map",
    "iterable",
    "iterator",
    "exception",
    "type",
    "schema",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(text: &str) -> Vec<String> {
        let parsed = extract(text);
        let symbols = parsed.facts.symbols.iter();
        symbols
            .map(|symbol| {
                format!(
                    "{:?} {} {}-{} {}",
                    symbol.kind(),
                    symbol.name,
                    symbol.line,
                    symbol.end_line,
                    symbol.doc
                )
            })
            .collect()
    }

    #[test]
    fn declarations_carry_lines_and_comments() {
        let found = symbols(
            "/**\n * @description Größe of a shop. More.\n * @author me\n */\n@IsTest(SeeAllData=false)\nprivate class Shop {\n  Integer a = 1, b; // of b\n  // Opens it\n  static testMethod void open() {\n  }\n  List<Map<Id, List<Row>>> rows { get; set; }\n  enum State { ON, OFF }\n}\ntrigger T on Shelf__c (after insert) {}\n",
        );
        assert_eq!(
            found,
            [
                "Class Shop 6-13 Größe of a shop.",
                "Var a 7-7 ",
                "Var b 7-7 ",
                "Method open 9-10 Opens it",
                "Var rows 11-11 ",
                "Enum State 12-12 ",
                "Const ON 12-12 ",
                "Const OFF 12-12 ",
                "Fn T 14-14 ",
            ]
        );
    }

    #[test]
    fn broken_text_ends() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        let text = include_str!(
            "../../tests/fixtures/resolve/apex-names/force-app/main/default/classes/Desk.cls"
        );
        let suffix = "(".repeat(300);
        let mut damaged = String::with_capacity(text.len() + suffix.len());
        for (at, _) in text.char_indices() {
            damaged.clear();
            damaged.push_str(&text[..at]);
            damaged.push_str(&suffix);
            extract(&text[..at]);
            extract(&text[at..]);
            extract(&damaged);
        }
        for sign in [
            "(", "[", "{", "a.", "-", "!", "if(", "new A<", "? ", "class A{", "A<", "A<A,", "a.b(",
        ] {
            extract(&format!(
                "class A {{ void b() {{ x = {}",
                sign.repeat(40_000)
            ));
        }
        proof.keep();
    }
}
