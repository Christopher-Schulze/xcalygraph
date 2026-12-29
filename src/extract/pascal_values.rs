//! Declarations of a Pascal unit that decide which routine a call runs: types with their members,
//! routines with the types of their parameters, variables, and per call what it is called on and
//! what it passes. The resolver picks the routine (`crate::resolve::pascal`).

use crate::domain::facts::{Facts, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::FastMap;

/// Parts of one path (`FList`, `Items[]`, `Head`).
pub const STEP: char = '|';
/// Between arguments or parameters; a type may hold commas.
pub const NEXT: char = ';';

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Word,
    Text,
    Number,
    Mark,
}

struct Token<'a> {
    kind: Kind,
    text: &'a str,
    byte: usize,
    line: u32,
}

/// A routine with a body: its bytes, the class it belongs to and what it declares.
struct Scope {
    from: usize,
    to: usize,
    owner: String,
    variables: FastMap<String, String>,
}

#[derive(Default)]
struct Routine {
    owner: String,
    name: String,
    line: u32,
    /// `constructor`, `class` or nothing.
    mark: &'static str,
    /// Names with type; an optional parameter ends in `?`.
    parameters: Vec<(String, String)>,
    result: String,
    /// `forward` or `external`: the body is elsewhere.
    declared: bool,
    overload: bool,
}

/// Adds two file-level identities. `PascalDeclarations`, one line per declaration, seen by other
/// files: `U unit` in the order of `uses`, `T type kind parent;.. outer` with the type around it
/// (`?` inside of a routine), `A alias type outer`, `M type name line mark parameter;.. result overload`
/// (declared in the type), `F type field type`, `R type property type`, `I type name line mark
/// parameter;.. result` (written), `D name line mark parameter;.. result`, `V variable type`.
/// `CallArguments`: `byte class path argument;..` per call.
pub(super) fn add(source: &str, facts: &mut Facts) {
    let tokens = tokens(source);
    let mut reader = Reader {
        source,
        tokens: &tokens,
        at: 0,
        lines: Vec::new(),
        scopes: Vec::new(),
        written: false,
    };
    reader.unit();
    let calls = reader.calls(facts);
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, lines) in [
        (SourceIdentityKind::PascalDeclarations, reader.lines),
        (SourceIdentityKind::CallArguments, calls),
    ] {
        if !lines.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    if !identities.is_empty() {
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}

/// Words, texts, numbers and marks without comments. Of `{$IFDEF A}X{$ELSE}Y{$ENDIF}` on one line
/// only the first part counts.
fn tokens(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let (mut at, mut line) = (0, 1u32);
    while at < bytes.len() {
        let start = at;
        let kind = match bytes[at] {
            b'\n' => {
                line += 1;
                at += 1;
                continue;
            }
            byte if byte.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at = source[at..].find('\n').map_or(bytes.len(), |end| at + end);
                continue;
            }
            b'{' | b'(' if bytes[at] == b'{' || bytes.get(at + 1) == Some(&b'*') => {
                let close = if bytes[at] == b'{' { "}" } else { "*)" };
                let end = source[at..]
                    .find(close)
                    .map_or(bytes.len(), |end| at + end + close.len());
                let comment = &source[at..end];
                let other = comment
                    .get(..6)
                    .is_some_and(|head| head.eq_ignore_ascii_case("{$else"));
                at = end;
                line += comment.matches('\n').count() as u32;
                if other {
                    let rest = source[at..].split('\n').next().unwrap_or_default();
                    let lower = rest.to_ascii_lowercase();
                    if let Some(end) = lower.find("{$end").or_else(|| lower.find("{$if")) {
                        at += end;
                    }
                }
                continue;
            }
            b'\'' => {
                at += 1;
                while at < bytes.len() && !matches!(bytes[at], b'\'' | b'\n') {
                    at += 1;
                }
                at = (at + 1).min(bytes.len());
                if bytes.get(at - 1) == Some(&b'\n') {
                    at -= 1;
                }
                Kind::Text
            }
            b'#' => {
                at += 1;
                while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'$') {
                    at += 1;
                }
                Kind::Text
            }
            byte if byte.is_ascii_digit() || byte == b'$' => {
                at += 1;
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric()
                        || bytes[at] == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit))
                {
                    at += 1;
                }
                Kind::Number
            }
            byte if byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'&') || byte >= 0x80 => {
                at += 1;
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' || bytes[at] >= 0x80)
                {
                    at += 1;
                }
                Kind::Word
            }
            _ => {
                at += 1;
                Kind::Mark
            }
        };
        found.push(Token {
            kind,
            text: source.get(start..at).unwrap_or_default(),
            byte: start,
            line,
        });
    }
    found
}

struct Reader<'a> {
    source: &'a str,
    tokens: &'a [Token<'a>],
    at: usize,
    lines: Vec<String>,
    scopes: Vec<Scope>,
    /// Behind `implementation`.
    written: bool,
}

const SECTIONS: [&str; 7] = [
    "type",
    "var",
    "threadvar",
    "const",
    "resourcestring",
    "label",
    "uses",
];
const ROUTINES: [&str; 5] = [
    "procedure",
    "function",
    "constructor",
    "destructor",
    "operator",
];
const VISIBILITY: [&str; 6] = [
    "private",
    "protected",
    "public",
    "published",
    "strict",
    "automated",
];
const DIRECTIVES: [&str; 25] = [
    "overload",
    "virtual",
    "override",
    "abstract",
    "static",
    "inline",
    "reintroduce",
    "dynamic",
    "stdcall",
    "cdecl",
    "safecall",
    "register",
    "pascal",
    "forward",
    "external",
    "final",
    "deprecated",
    "platform",
    "message",
    "assembler",
    "varargs",
    "experimental",
    "noreturn",
    "nostackframe",
    "winapi",
];

impl<'a> Reader<'a> {
    fn text(&self, at: usize) -> &'a str {
        self.tokens.get(at).map_or("", |token| token.text)
    }

    fn is(&self, word: &str) -> bool {
        self.text(self.at).eq_ignore_ascii_case(word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    fn word(&self) -> String {
        self.text(self.at)
            .trim_start_matches('&')
            .to_ascii_lowercase()
    }

    fn is_word(&self) -> bool {
        self.tokens
            .get(self.at)
            .is_some_and(|token| token.kind == Kind::Word)
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self.is(word);
        if found {
            self.at += 1;
        }
        found
    }

    /// Goes behind the next `;` outside brackets.
    fn statement_end(&mut self) {
        let mut depth = 0usize;
        while !self.done() {
            match self.text(self.at) {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                ";" if depth == 0 => {
                    self.at += 1;
                    return;
                }
                _ => {}
            }
            self.at += 1;
        }
    }

    fn unit(&mut self) {
        while !self.done() {
            if self.eat("implementation") {
                self.written = true;
            } else if self.is_any(&SECTIONS) {
                self.section(&mut None, "");
            } else if self.is_any(&ROUTINES)
                || self.is("class") && !self.text(self.at + 1).is_empty()
            {
                self.routine(None, &FastMap::default());
            } else if self.is("begin") {
                self.body();
            } else {
                self.at += 1;
            }
        }
    }

    /// `type`, `var`, `const` or `uses` with everything that belongs to it. Variables go to
    /// `variables` or to the unit.
    fn section(&mut self, variables: &mut Option<FastMap<String, String>>, owner: &str) {
        let what = self.word();
        self.at += 1;
        if what == "uses" {
            self.units();
            return;
        }
        if what == "label" {
            self.statement_end();
            return;
        }
        // A type of a routine is known to that one only.
        let outer = if variables.is_some() { "?" } else { owner };
        // `[TestFixture]` in front of a type.
        let attributes = |reader: &mut Self| {
            while what == "type" && reader.is("[") {
                reader.group();
            }
        };
        attributes(self);
        while self.is_word()
            && !self.is_any(&SECTIONS)
            && !self.is_any(&ROUTINES)
            && !self.is_any(&VISIBILITY)
            && !self.is_any(&[
                "implementation",
                "begin",
                "end",
                "initialization",
                "finalization",
                "class",
                "property",
                "case",
            ])
        {
            let before = self.at;
            if what == "type" {
                self.type_declaration(outer);
            } else {
                for (name, type_name) in self.names() {
                    match variables {
                        Some(variables) => {
                            variables.insert(name, type_name);
                        }
                        None if owner.is_empty() => {
                            self.lines.push(format!("V\t{name}\t{type_name}"));
                        }
                        None => self.lines.push(format!("F\t{owner}\t{name}\t{type_name}")),
                    }
                }
                self.statement_end();
            }
            if self.at == before {
                self.at += 1;
            }
            attributes(self);
        }
    }

    /// `uses Shop.Rows, Config in 'src/Config.pas';` in this order: the last unit wins.
    fn units(&mut self) {
        while !self.done() && !self.eat(";") {
            let mut name = String::new();
            while self.is_word() && !self.is("in") {
                name.push_str(&self.word());
                self.at += 1;
                if !self.eat(".") {
                    break;
                }
                name.push('.');
            }
            if !name.is_empty() {
                self.lines.push(format!("U\t{name}"));
            }
            while !self.done() && !self.is(";") && !self.eat(",") {
                self.at += 1;
            }
        }
    }

    /// `A, B: Integer`; the place is behind the type. A constant without a type is left out.
    fn names(&mut self) -> Vec<(String, String)> {
        let mut names = Vec::new();
        while self.is_word() {
            names.push(self.word());
            self.at += 1;
            if !self.eat(",") {
                break;
            }
        }
        if !self.eat(":") {
            return Vec::new();
        }
        let type_name = self.type_text();
        names
            .into_iter()
            .map(|name| (name, type_name.clone()))
            .collect()
    }

    /// A type in lower case without spaces: `array of tfoo`, `tlist<tfoo>`, `^tfoo`,
    /// `function:tfoo`. The place is behind it.
    fn type_text(&mut self) -> String {
        if self.eat("packed") {
            return self.type_text();
        }
        if self.eat("^") {
            return format!("^{}", self.type_text());
        }
        if self.eat("array") {
            if self.is("[") {
                self.group();
            }
            self.eat("of");
            return format!("array of {}", self.type_text());
        }
        if self.eat("set") {
            self.eat("of");
            return format!("set of {}", self.type_text());
        }
        if self.eat("class") {
            self.eat("of");
            return format!("class of {}", self.type_text());
        }
        if self.eat("reference") {
            self.eat("to");
            return self.type_text();
        }
        if self.is_any(&["procedure", "function"]) {
            self.at += 1;
            if self.is("(") {
                self.group();
            }
            let result = if self.eat(":") {
                self.type_text()
            } else {
                String::new()
            };
            if self.eat("of") {
                self.eat("object");
            }
            return format!("function:{result}");
        }
        if self.is("record") {
            // A type without a name.
            self.at += 1;
            self.members("");
            return "record".to_owned();
        }
        if self.is("(") {
            self.group();
            return "enum".to_owned();
        }
        let mut text = String::new();
        while self.is_word() {
            text.push_str(&self.word());
            self.at += 1;
            if !self.is(".") {
                break;
            }
            text.push('.');
            self.at += 1;
        }
        if self.is("<") && !text.is_empty() {
            text.push_str(&self.generic());
            // `TOuter<T>.TInner`
            if self.is(".") {
                self.at += 1;
                return self.type_text();
            }
        }
        // `string[20]`
        if self.is("[") && text == "string" {
            self.group();
        }
        text
    }

    /// `<string,tfoo>`; nothing if the bracket is a comparison.
    fn generic(&mut self) -> String {
        let start = self.at;
        let mut text = String::new();
        let mut depth = 0usize;
        while let Some(token) = self.tokens.get(self.at) {
            match token.text {
                "<" => depth += 1,
                ">" => depth -= 1,
                "," | "." | ":" | ";" | "[" | "]" | "^" => {}
                _ if token.kind == Kind::Word => {}
                _ => break,
            }
            if token.text == ":" {
                // Constraints say nothing about the type.
                while !self.done() && !matches!(self.text(self.at), "," | ";" | ">") {
                    self.at += 1;
                }
                continue;
            }
            if token.text == ";" {
                text.push(',');
                self.at += 1;
                continue;
            }
            text.push_str(&token.text.to_ascii_lowercase());
            self.at += 1;
            if depth == 0 {
                return text;
            }
        }
        self.at = start + 1;
        String::new()
    }

    /// Goes behind the bracket that closes the one here.
    fn group(&mut self) {
        let mut depth = 0usize;
        while !self.done() {
            match self.text(self.at) {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.at += 1;
            if depth == 0 {
                return;
            }
        }
    }

    /// `TList<T> = class(TBase, IList) .. end;` inside of the type `outer`, if there is one.
    fn type_declaration(&mut self, outer: &str) {
        let mut name = self.word();
        self.at += 1;
        if self.is("<") {
            name.push_str(&self.generic());
        }
        if !self.eat("=") {
            self.statement_end();
            return;
        }
        self.eat("packed");
        // `type TOwn = type Integer`
        self.eat("type");
        let kind = self.word();
        let object = matches!(
            kind.as_str(),
            "class" | "record" | "object" | "interface" | "dispinterface"
        ) && !self.text(self.at + 1).eq_ignore_ascii_case("of");
        if !object {
            let text = self.type_text();
            let mut line = format!("A\t{name}\t{text}");
            if !outer.is_empty() {
                line.push('\t');
                line.push_str(outer);
            }
            self.lines.push(line);
            self.statement_end();
            return;
        }
        self.at += 1;
        // `TNode = class;` only announces the type.
        if self.eat(";") {
            return;
        }
        while self.is_any(&["sealed", "abstract"]) {
            self.at += 1;
        }
        let helper = self.eat("helper");
        let mut parents = Vec::new();
        if self.eat("(") {
            while !self.done() && !self.eat(")") {
                let before = self.at;
                let parent = self.type_text();
                if !parent.is_empty() {
                    parents.push(parent);
                }
                self.eat(",");
                if self.at == before {
                    self.at += 1;
                }
            }
        }
        let mut kind = kind;
        if helper {
            self.eat("for");
            kind = format!("helper:{}", self.type_text());
        }
        let mut line = format!("T\t{name}\t{kind}\t{}", parents.join(&NEXT.to_string()));
        if !outer.is_empty() {
            line.push('\t');
            line.push_str(outer);
        }
        self.lines.push(line);
        // `EShop = class(Exception);`
        if self.eat(";") {
            return;
        }
        if self.is("[") {
            self.group();
        }
        self.members(&name);
        self.statement_end();
    }

    /// The members of a type up to its `end`.
    fn members(&mut self, owner: &str) {
        let mut depth = 0usize;
        while !self.done() {
            let before = self.at;
            if self.eat("end") {
                return;
            }
            if self.is_any(&VISIBILITY) && !matches!(self.text(self.at + 1), ":" | ",") {
                self.at += 1;
            } else if self.is_any(&["type", "var", "const"]) {
                self.section(&mut None, if owner.is_empty() { "?" } else { owner });
            } else if self.is("[") {
                // An attribute.
                self.group();
            } else if self.is_any(&ROUTINES) || self.is("class") {
                if let Some(mut routine) = self.header() {
                    self.directives(&mut routine);
                    self.lines.push(member_line("M", owner, &routine));
                }
            } else if self.eat("property") {
                self.property(owner);
            } else if self.eat("case") {
                // Parts of a variant record are fields as well.
                while !self.done() && !self.eat("of") {
                    self.at += 1;
                }
            } else if self.eat("(") {
                depth += 1;
            } else if self.eat(")") {
                depth = depth.saturating_sub(1);
            } else if self.is_word() {
                for (name, type_name) in self.names() {
                    self.lines.push(format!("F\t{owner}\t{name}\t{type_name}"));
                }
            } else {
                self.at += 1;
            }
            if self.at == before {
                self.at += 1;
            }
        }
        let _ = depth;
    }

    /// `property Items[Index: Integer]: TRow read GetRow write SetRow; default;`
    fn property(&mut self, owner: &str) {
        let mut name = self.word();
        self.at += 1;
        if self.is("[") {
            self.group();
            name.push_str("[]");
        }
        if self.eat(":") {
            let type_name = self.type_text();
            self.lines.push(format!("R\t{owner}\t{name}\t{type_name}"));
            self.statement_end();
            if self.eat("default") {
                self.lines.push(format!("R\t{owner}\t[]\t{type_name}"));
                self.eat(";");
            }
        } else {
            self.statement_end();
        }
    }

    /// `class function TShop.Load(const Path: string = ''): TShop;` up to its directives.
    fn header(&mut self) -> Option<Routine> {
        let line = self.tokens.get(self.at)?.line;
        let mut mark = "";
        if self.eat("class") {
            mark = if self.is("constructor") {
                "class constructor"
            } else {
                "class"
            };
            if !self.is_any(&ROUTINES) {
                // `class var Count: Integer;`
                return None;
            }
        }
        if self.is("constructor") && mark.is_empty() {
            mark = "constructor";
        }
        self.at += 1;
        let mut path = Vec::new();
        while self.is_word() {
            let mut name = self.word();
            self.at += 1;
            if self.is("<") {
                let generic = self.generic();
                if self.is(".") {
                    name.push_str(&generic);
                }
            }
            path.push(name);
            if !self.eat(".") {
                break;
            }
        }
        let name = path.pop()?;
        // `TShop.TRow` of `procedure TShop<T>.TRow.Load;`
        let owner = if path.len() > 1 {
            let types: Vec<&str> = path
                .iter()
                .map(|part| part.split('<').next().unwrap_or(part))
                .collect();
            types.join(".")
        } else {
            path.pop().unwrap_or_default()
        };
        let mut routine = Routine {
            owner,
            name,
            line,
            mark,
            ..Routine::default()
        };
        if self.eat("(") {
            while !self.done() && !self.eat(")") {
                let before = self.at;
                while self.is_any(&["const", "var", "out", "constref"])
                    && self.text(self.at + 1) != ":"
                {
                    self.at += 1;
                }
                if self.is("[") {
                    self.group();
                }
                let mut names = Vec::new();
                while self.is_word() {
                    names.push(self.word());
                    self.at += 1;
                    if !self.eat(",") {
                        break;
                    }
                }
                let mut type_name = if self.eat(":") {
                    self.type_text()
                } else {
                    // `const Buffer` takes anything.
                    "*".to_owned()
                };
                if self.eat("=") {
                    type_name.push('?');
                    while !self.done() && !matches!(self.text(self.at), ";" | ")") {
                        if matches!(self.text(self.at), "(" | "[") {
                            self.group();
                        } else {
                            self.at += 1;
                        }
                    }
                }
                routine
                    .parameters
                    .extend(names.into_iter().map(|name| (name, type_name.clone())));
                self.eat(";");
                if self.at == before {
                    self.at += 1;
                }
            }
        }
        if self.eat(":") {
            routine.result = self.type_text();
        }
        // `function IRow.Load = LoadRow;`
        if self.is("=") {
            self.statement_end();
            return None;
        }
        self.eat(";");
        Some(routine)
    }

    fn directives(&mut self, routine: &mut Routine) {
        while self.is_any(&DIRECTIVES) {
            routine.declared |= self.is_any(&["forward", "external"]);
            // An override leaves the other overloads of its parent in place.
            routine.overload |= self.is_any(&["overload", "override"]);
            self.statement_end();
        }
    }

    /// A routine with its local declarations and its body, or its declaration alone.
    /// `outer` is the class of the routine around it, if there is one around it.
    fn routine(&mut self, outer: Option<&str>, around: &FastMap<String, String>) {
        let from = self
            .tokens
            .get(self.at)
            .map_or(self.source.len(), |token| token.byte);
        let Some(mut routine) = self.header() else {
            self.statement_end();
            return;
        };
        self.directives(&mut routine);
        routine.declared |= !self.written && routine.owner.is_empty();
        let inside_program =
            !self.written && (self.is("begin") || self.is_any(&SECTIONS) && self.program_routine());
        if routine.declared && !inside_program {
            self.lines.push(member_line("D", "", &routine));
            return;
        }
        let owner = if routine.owner.is_empty() {
            outer.unwrap_or_default().to_owned()
        } else {
            routine.owner.clone()
        };
        // A routine inside a routine is known to that one only.
        if outer.is_none() {
            self.lines.push(member_line("I", &routine.owner, &routine));
        }
        let mut variables = around.clone();
        for (name, type_name) in &routine.parameters {
            let type_name = type_name.trim_end_matches(['?', '*']);
            variables.insert(name.clone(), type_name.to_owned());
        }
        if !routine.result.is_empty() {
            variables.insert("result".to_owned(), routine.result.clone());
        }
        let mut variables = Some(variables);
        while !self.done() {
            if self.is_any(&SECTIONS) {
                self.section(&mut variables, "");
            } else if self.is_any(&ROUTINES) {
                let known = variables.clone().unwrap_or_default();
                self.routine(Some(&owner), &known);
            } else if self.is_any(&["begin", "asm"]) {
                self.body();
                if !self.behind_else() {
                    break;
                }
            } else {
                break;
            }
        }
        let to = self
            .tokens
            .get(self.at)
            .map_or(self.source.len(), |token| token.byte);
        self.scopes.push(Scope {
            from,
            to,
            owner,
            variables: variables.unwrap_or_default(),
        });
    }

    /// Whether another body for the same head follows: `{$ELSE} var .. begin .. end; {$ENDIF}`.
    fn behind_else(&self) -> bool {
        let (Some(last), Some(next)) = (
            self.at.checked_sub(1).and_then(|at| self.tokens.get(at)),
            self.tokens.get(self.at),
        ) else {
            return false;
        };
        (self.is_any(&["begin", "var", "const"]))
            && self
                .source
                .get(last.byte..next.byte)
                .is_some_and(|between| between.to_ascii_lowercase().contains("{$else"))
    }

    /// Whether a `var` or `const` behind a header leads to its body, as in a program.
    fn program_routine(&self) -> bool {
        self.tokens[self.at..]
            .iter()
            .map(|token| token.text)
            .find(|text| {
                text.eq_ignore_ascii_case("begin") || text.eq_ignore_ascii_case("implementation")
            })
            .is_some_and(|text| text.eq_ignore_ascii_case("begin"))
    }

    /// Goes behind the `end` of a block, with inline variables `var Row := ..` left out.
    fn body(&mut self) {
        let mut depth = 0usize;
        while !self.done() {
            if self.is_any(&["begin", "case", "try", "asm", "record"]) {
                depth += 1;
            } else if self.is("end") {
                depth = depth.saturating_sub(1);
            }
            self.at += 1;
            if depth == 0 {
                self.eat(";");
                return;
            }
        }
    }

    /// What each call is called on and what it passes.
    fn calls(&self, facts: &Facts) -> Vec<String> {
        let mut lines = Vec::new();
        for reference in &facts.refs {
            if !matches!(reference.kind, RefKind::Call | RefKind::Value)
                || reference.byte == NO_BYTE
            {
                continue;
            }
            let byte = reference.byte as usize;
            let at = self.tokens.partition_point(|token| token.byte < byte);
            if self.tokens.get(at).is_none_or(|token| token.byte != byte) {
                continue;
            }
            let scope = self
                .scopes
                .iter()
                .filter(|scope| (scope.from..scope.to).contains(&byte))
                .min_by_key(|scope| scope.to - scope.from);
            let start = self.path_start(at);
            let path = if start == at {
                String::new()
            } else {
                self.path(scope, start, at - 1).unwrap_or("?".to_owned())
            };
            let inherited =
                start > 0 && start == at && self.text(start - 1).eq_ignore_ascii_case("inherited");
            let path = if inherited {
                "inherited".to_owned()
            } else {
                path
            };
            // A variable of the routine is no routine.
            let name = reference.name.to_ascii_lowercase();
            let local =
                path.is_empty() && scope.is_some_and(|scope| scope.variables.contains_key(&name));
            if reference.kind == RefKind::Value {
                if local {
                    lines.push(format!("{byte}\t\t!\t"));
                }
                continue;
            }
            let open = self.behind_generic(at + 1);
            // `Config.Name` in an expression reads a field unless it is a function.
            let read = !path.is_empty()
                && !inherited
                && self.text(open) != "("
                && !self.starts_statement(start);
            let arguments = if self.text(open) == "(" {
                self.arguments(scope, open)
            } else {
                Vec::new()
            };
            lines.push(format!(
                "{byte}\t{}\t{}\t{}",
                scope.map_or("", |scope| scope.owner.as_str()),
                if local {
                    "!".to_owned()
                } else if read {
                    format!("={path}")
                } else {
                    path
                },
                arguments.join(&NEXT.to_string()),
            ));
        }
        lines
    }

    fn starts_statement(&self, at: usize) -> bool {
        at == 0
            || [
                ";", "begin", "then", "else", "do", ":", "try", "finally", "except", "repeat",
            ]
            .iter()
            .any(|word| self.text(at - 1).eq_ignore_ascii_case(word))
    }

    /// The place behind `<T>` of `Load<T>(x)`.
    fn behind_generic(&self, at: usize) -> usize {
        if self.text(at) != "<" {
            return at;
        }
        let mut end = at;
        let mut depth = 0usize;
        while let Some(token) = self.tokens.get(end) {
            match token.text {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return end + 1;
                    }
                }
                "," | "." => {}
                _ if token.kind == Kind::Word => {}
                _ => return at,
            }
            end += 1;
        }
        at
    }

    /// The first token of the path that ends in the name at `at`.
    fn path_start(&self, at: usize) -> usize {
        let mut start = at;
        while start > 1 && self.text(start - 1) == "." {
            let mut before = start - 2;
            // Brackets and `^` behind a name.
            loop {
                match self.text(before) {
                    ")" | "]" | ">" => {
                        let Some(open) = self.opening(before) else {
                            return start;
                        };
                        if open == 0 {
                            return open;
                        }
                        // `(Row as TRow).Load` starts with the bracket.
                        let named = self.tokens[open - 1].kind == Kind::Word
                            && !is_keyword(self.text(open - 1))
                            || matches!(self.text(open - 1), ")" | "]" | "^" | ">");
                        if !named {
                            return open;
                        }
                        before = open - 1;
                    }
                    "^" if before > 0 => before -= 1,
                    _ => break,
                }
            }
            if self.tokens[before].kind != Kind::Word {
                return start;
            }
            start = before;
        }
        start
    }

    fn opening(&self, close: usize) -> Option<usize> {
        let (open, shut) = match self.text(close) {
            ")" => ("(", ")"),
            "]" => ("[", "]"),
            _ => ("<", ">"),
        };
        let mut depth = 0usize;
        for at in (0..=close).rev() {
            let text = self.text(at);
            if text == shut {
                depth += 1;
            } else if text == open {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            } else if shut == ">" && matches!(text, ";" | "(" | ")") {
                return None;
            }
        }
        None
    }

    /// The path from `start` up to `end`: `:tlist|items[]|head()`; a variable of the routine is
    /// its type with a colon.
    fn path(&self, scope: Option<&Scope>, start: usize, end: usize) -> Option<String> {
        let mut path = String::new();
        let mut at = start;
        if self.text(at) == "(" {
            // `(Row as TRow)`
            let close = (at..end).find(|&close| self.opening(close) == Some(at))?;
            if close < 2 || !self.text(close - 2).eq_ignore_ascii_case("as") {
                return None;
            }
            path = format!(":{}", self.text(close - 1).to_ascii_lowercase());
            at = close + 1;
        }
        while at < end {
            let token = &self.tokens[at];
            match token.text {
                "." => {
                    path.push(STEP);
                    at += 1;
                }
                "^" => {
                    path.push('^');
                    at += 1;
                }
                "(" | "[" => {
                    let mut depth = 0usize;
                    let open = token.text;
                    while at < end {
                        match self.text(at) {
                            "(" | "[" => depth += 1,
                            ")" | "]" => depth -= 1,
                            _ => {}
                        }
                        at += 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    path.push_str(if open == "(" { "()" } else { "[]" });
                }
                "<" => {
                    let behind = self.behind_generic(at);
                    if behind == at {
                        return None;
                    }
                    for part in &self.tokens[at..behind] {
                        path.push_str(&part.text.to_ascii_lowercase());
                    }
                    at = behind;
                }
                _ if token.kind == Kind::Word => {
                    let name = token.text.trim_start_matches('&').to_ascii_lowercase();
                    let local = scope
                        .filter(|_| path.is_empty())
                        .and_then(|scope| scope.variables.get(&name));
                    match local {
                        Some(type_name) if type_name.is_empty() => return None,
                        Some(type_name) => {
                            path.push(':');
                            path.push_str(type_name);
                        }
                        None => path.push_str(&name),
                    }
                    at += 1;
                }
                _ => return None,
            }
        }
        (!path.is_empty()).then_some(path)
    }

    /// The forms of the arguments in the brackets at `open`.
    fn arguments(&self, scope: Option<&Scope>, open: usize) -> Vec<String> {
        let mut found = Vec::new();
        let mut depth = 0usize;
        let mut from = open + 1;
        for at in open..self.tokens.len() {
            match self.text(at) {
                "(" | "[" => depth += 1,
                ")" | "]" => {
                    depth -= 1;
                    if depth == 0 {
                        if at > from {
                            found.push(self.form(scope, from, at));
                        }
                        break;
                    }
                }
                "," if depth == 1 => {
                    found.push(self.form(scope, from, at));
                    from = at + 1;
                }
                ";" => break,
                _ => {}
            }
        }
        found
    }

    /// The different types of the elements between `from` and `to`; `?` for one that is no number,
    /// text or variable of the routine.
    fn elements(&self, scope: Option<&Scope>, from: usize, to: usize) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let (mut start, mut depth) = (from, 0usize);
        for at in from..=to {
            match self.text(at) {
                "(" | "[" => depth += 1,
                ")" | "]" if at < to => depth = depth.saturating_sub(1),
                _ => {}
            }
            if at < to && (depth > 0 || self.text(at) != ",") {
                continue;
            }
            let single = at == start + 1 || at == start + 2 && self.text(start) == "-";
            let form = single.then(|| self.form(scope, start, at));
            let known = form
                .as_deref()
                .and_then(|form| form.strip_prefix(':'))
                .filter(|form| !form.contains(['<', '[', '(', '^', ' ', ',', NEXT, STEP]))
                .unwrap_or("?");
            if !found.iter().any(|other| other == known) {
                found.push(known.to_owned());
            }
            start = at + 1;
        }
        found
    }

    /// The form of one argument: `:type`, a path, or `?`.
    fn form(&self, scope: Option<&Scope>, from: usize, to: usize) -> String {
        let unknown = || "?".to_owned();
        let Some(first) = self.tokens.get(from) else {
            return unknown();
        };
        if to == from + 1 {
            match first.kind {
                Kind::Number => {
                    let text = first.text;
                    let float = !text.starts_with('$') && text.contains('.');
                    return if float { ":#float" } else { ":#integer" }.to_owned();
                }
                Kind::Text => {
                    let one = first.text.len() == 3 || first.text.starts_with('#');
                    return if one { ":#char" } else { ":#string" }.to_owned();
                }
                _ => {}
            }
            match first.text.to_ascii_lowercase().as_str() {
                "true" | "false" => return ":boolean".to_owned(),
                "nil" => return ":#nil".to_owned(),
                "self" => {
                    return scope
                        .filter(|scope| !scope.owner.is_empty())
                        .map_or_else(unknown, |scope| format!(":{}", scope.owner));
                }
                _ => {}
            }
        }
        if first.text == "-" && to == from + 2 {
            return self.form(scope, from + 1, to);
        }
        if first.text == "@" {
            return ":#pointer".to_owned();
        }
        // `[One, Two]`: a list with the types of its elements.
        if first.text == "[" && self.opening(to - 1) == Some(from) {
            return format!(
                ":#list,{}",
                self.elements(scope, from + 1, to - 1).join(",")
            );
        }
        let part = &self.tokens[from..to];
        // `'a' + Name` is a text whatever else is in it.
        if part
            .iter()
            .any(|token| token.kind == Kind::Text && token.text.len() != 3)
            && self
                .flat(from, to)
                .all(|text| text == "+" || is_plain(text))
        {
            return ":#string".to_owned();
        }
        // `Bits shr 3` is a whole number, `Count * 8` one of some kind.
        let whole = |text: &str| {
            ["shr", "shl", "div", "mod"]
                .iter()
                .any(|word| text.eq_ignore_ascii_case(word))
        };
        let signs = |text: &str| matches!(text, "+" | "-" | "*") || whole(text);
        let number = |text: &str| text.starts_with(|ch: char| ch.is_ascii_digit());
        let simple =
            |text: &str| signs(text) || is_plain(text) || matches!(text, "." | "(" | "[" | "^");
        if self.flat(from, to).all(simple) {
            if self.flat(from, to).any(whole) {
                return ":#integer".to_owned();
            }
            if self.flat(from, to).any(signs) && self.flat(from, to).any(number) {
                return ":#number".to_owned();
            }
        }
        if first.kind != Kind::Word
            || is_keyword(first.text)
            || self
                .flat(from, to)
                .any(|text| !is_plain(text) && !matches!(text, "." | "(" | "[" | "^" | "<"))
        {
            return unknown();
        }
        self.path(scope, from, to).unwrap_or_else(unknown)
    }

    /// The texts outside brackets; an opening bracket stands for its group.
    fn flat(&self, from: usize, to: usize) -> impl Iterator<Item = &'a str> + '_ {
        let mut depth = 0usize;
        (from..to).filter_map(move |at| {
            let text = self.text(at);
            match text {
                "(" | "[" => {
                    depth += 1;
                    (depth == 1).then_some(text)
                }
                ")" | "]" => {
                    depth = depth.saturating_sub(1);
                    None
                }
                _ => (depth == 0).then_some(text),
            }
        })
    }
}

/// A name, number or text.
fn is_plain(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '&' | '\'' | '#' | '$'))
        && !is_keyword(text)
}

fn is_keyword(text: &str) -> bool {
    [
        "and",
        "or",
        "not",
        "xor",
        "div",
        "mod",
        "shl",
        "shr",
        "in",
        "is",
        "as",
        "then",
        "do",
        "of",
        "else",
        "to",
        "if",
        "while",
        "until",
        "case",
        "begin",
        "end",
        "for",
        "with",
        "raise",
        "exit",
        "inherited",
        "repeat",
        "try",
        "except",
        "finally",
        "on",
        "function",
        "procedure",
    ]
    .iter()
    .any(|word| text.eq_ignore_ascii_case(word))
}

fn member_line(kind: &str, owner: &str, routine: &Routine) -> String {
    let parameters: Vec<&str> = routine
        .parameters
        .iter()
        .map(|(_, type_name)| type_name.as_str())
        .collect();
    format!(
        "{kind}\t{owner}\t{}\t{}\t{}\t{}\t{}\t{}",
        routine.name,
        routine.line,
        routine.mark,
        parameters.join(&NEXT.to_string()),
        routine.result,
        if routine.overload { "overload" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "unit A;\ninterface\nuses B, C;\ntype\n  TKind = (One, Two);\n  TRow<T: class> = class(TBase<T>, IRow)\n  strict private\n    FItems, FMore: array of T; { a comment; }\n  public\n    constructor Create(const N: Integer = 1; var Buffer); overload; virtual;\n    class function Load<X>(const {$IFDEF F}A{$ELSE}B{$ENDIF}: string): TRow<X>; static;\n    property Items[I: Integer]: T read GetItem; default;\n  end;\nprocedure Run(X: Integer); overload;\nimplementation\nprocedure Run(X: Integer);\nvar\n  L: TRow<TKind>;\n  procedure Inner;\n  begin\n  end;\nbegin\n  L.Items[0].Load('it''s', X, -1.5, nil, L[1]);\nend;\nend.\n";

    fn read(source: &str) -> (Vec<String>, Vec<(String, usize)>) {
        let tokens = tokens(source);
        let mut reader = Reader {
            source,
            tokens: &tokens,
            at: 0,
            lines: Vec::new(),
            scopes: Vec::new(),
            written: false,
        };
        reader.unit();
        let calls = (0..tokens.len())
            .filter(|&at| reader.text(at + 1) == "(")
            .map(|at| {
                let scope = reader
                    .scopes
                    .iter()
                    .find(|scope| (scope.from..scope.to).contains(&tokens[at].byte));
                let start = reader.path_start(at);
                let path = (start < at)
                    .then(|| reader.path(scope, start, at - 1))
                    .flatten()
                    .unwrap_or_default();
                let arguments = reader.arguments(scope, at + 1).join(";");
                (format!("{path} {arguments}"), at)
            })
            .collect();
        (reader.lines, calls)
    }

    #[test]
    fn declarations_and_calls_are_read() {
        let (lines, calls) = read(SOURCE);
        assert_eq!(
            lines,
            [
                "U\tb",
                "U\tc",
                "A\ttkind\tenum",
                "T\ttrow<t>\tclass\ttbase<t>;irow",
                "F\ttrow<t>\tfitems\tarray of t",
                "F\ttrow<t>\tfmore\tarray of t",
                "M\ttrow<t>\tcreate\t10\tconstructor\tinteger?;*\t\toverload",
                "M\ttrow<t>\tload\t11\tclass\tstring\ttrow<x>\t",
                "R\ttrow<t>\titems[]\tt",
                "R\ttrow<t>\t[]\tt",
                "D\t\trun\t14\t\tinteger\t\toverload",
                "I\t\trun\t16\t\tinteger\t\t",
            ]
        );
        let last = calls.last().map(|(text, _)| text.as_str());
        assert_eq!(
            last,
            Some(":trow<tkind>|items[] :#string;:integer;:#float;:#nil;:trow<tkind>[]")
        );
    }

    #[test]
    fn cut_and_changed_sources_end() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        for (at, _) in SOURCE.char_indices() {
            for changed in [
                SOURCE[..at].to_owned(),
                SOURCE[at..].to_owned(),
                format!("{}(<{}", &SOURCE[..at], &SOURCE[at..]),
                format!("{}'{}", &SOURCE[..at], &SOURCE[at..]),
                format!("{} class {}", &SOURCE[..at], &SOURCE[at..]),
            ] {
                let (lines, _) = read(&changed);
                assert!(lines.iter().all(|line| !line.contains('\n')), "{changed}");
            }
        }
        proof.keep();
    }
}
