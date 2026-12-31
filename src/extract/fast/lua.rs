//! Lua reader: recursive descent over the tokens of `lua_tokens`, with the facts of the tree-sitter
//! engine (`queries/lua.scm`, the reads of `tree_reads` and the scopes of `lang::lua`), or `None`
//! for the engine. It reads Lua 5.1 to 5.5, LuaJIT and Luau; the grammar knows no types, no
//! `continue`, no `+=` and not every escape. The differential oracle in this file proves parity.

use super::lexer::{Tok, Token};
use super::lua_tokens;
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind,
    Symbol,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use crate::extract::lang::lua::{self, Given, Step, Target};
use smallvec::SmallVec;

type Bail<T> = Result<T, ()>;

/// Extracts Lua facts without a syntax tree, or returns `None` for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    super::reader_starts();
    let toks = lua_tokens::tokens(source);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        pos: 0,
        defs: Vec::new(),
        refs: Vec::new(),
        reads: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        steps: Vec::new(),
        functions: Functions::default(),
        linked: SmallVec::new(),
        passed: (0, SmallVec::new()),
        returned: None,
        depth: 0,
    };
    if skim.parse_file().is_err() {
        super::given_up(skim.tok(skim.pos).map_or(u32::MAX, |token| token.start));
        return None;
    }
    let steps = std::mem::take(&mut skim.steps);
    let reads = std::mem::take(&mut skim.reads);
    let returned = skim.returned;
    let mut parsed = skim.assemble();
    crate::extract::declared_names::add(FileType::Lua, source, &parsed.spans, &mut parsed.facts);
    let mut reader = Reader::new(&parsed.spans, &parsed.facts);
    for token in reads {
        let word = &text[token.start as usize..token.end as usize];
        if reader.matters(word) {
            reader.note(Role::Read, token.start, word, token.line);
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
    lua::bind(source, &mut parsed, returned, steps);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

struct RawDef<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    kind: SymKind,
    /// Where the body of `function f() .. end` starts.
    body: Option<usize>,
    /// Where the parameters of the function end that the definition closes with.
    head: Option<usize>,
    /// The comments that describe it stand between these two tokens of `sig`.
    above: Option<(Option<usize>, usize)>,
}

struct RawRef<'a> {
    kind: RefKind,
    /// The token of the name.
    name: usize,
    qualifier: Option<&'a str>,
    arity: u8,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// The token of a name.
    Name(usize),
    /// `row.name`: the token of the name.
    Member(usize),
    /// `row[1]`
    Element,
    Call,
    /// The token of a text.
    Text(usize),
    /// A number, `true`, `false` or a value behind a sign.
    Literal,
    /// `{ .. }`, and whether something is in it.
    Table(bool),
    Function,
    /// An operation or a value in brackets.
    Computed,
    Other,
}

#[derive(Clone, Copy)]
struct Expr<'a> {
    form: Form,
    given: Given<'a>,
    /// Where the parameters of the function end that the expression closes with.
    head: Option<usize>,
}

impl Expr<'_> {
    fn new(form: Form) -> Self {
        Expr {
            form,
            given: Given::Other,
            head: None,
        }
    }

    fn is_constant(&self) -> bool {
        matches!(self.form, Form::Text(_) | Form::Literal | Form::Table(true))
    }
}

/// What a call hands over.
#[derive(Default)]
struct Arguments<'a> {
    count: usize,
    /// The text of the first argument when it is one.
    first: Option<&'a str>,
    /// The last argument that is a text.
    text: Option<&'a str>,
    /// What the last argument is.
    class: Option<Given<'a>>,
    /// The names that are handed over, also as values of the fields of a table.
    tables: SmallVec<[&'a str; 4]>,
    /// The first argument is the function `require`.
    loads: bool,
    /// A comment stands in front of the first argument.
    commented: bool,
    head: Option<usize>,
}

/// `open = function(a) .. end` in a table.
struct FunctionField {
    start: usize,
    name: usize,
    end: usize,
    head: usize,
    /// The last token of the field in front, or the opening brace.
    behind: usize,
}

/// The functions of the table that was read last.
#[derive(Default)]
struct Functions {
    fields: SmallVec<[FunctionField; 2]>,
    /// The table has a single field and no comment beside it.
    alone: bool,
}

struct Body {
    parameters: usize,
    /// Where the first statement starts.
    block: Option<usize>,
}

/// Where a statement stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    File,
    Block,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    /// The tokens that are no comments.
    sig: Vec<usize>,
    pos: usize,
    defs: Vec<RawDef<'a>>,
    refs: Vec<RawRef<'a>>,
    /// Names that are read as values.
    reads: Vec<Token>,
    imports: Vec<Import>,
    /// Name of a variable of the environment and the call that reads it.
    envs: Vec<(&'a str, usize)>,
    /// What binds names, in the order of the scopes.
    steps: Vec<Step<'a>>,
    functions: Functions,
    /// The names that are values of fields in the table that was read last.
    linked: SmallVec<[&'a str; 4]>,
    /// Where the last call ends and the names that it got.
    passed: (usize, SmallVec<[&'a str; 4]>),
    /// The last `return` of the file and the name that it gives back.
    returned: Option<(usize, Option<&'a str>)>,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

pub(in crate::extract) fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "false"
            | "for"
            | "function"
            | "if"
            | "in"
            | "local"
            | "nil"
            | "not"
            | "or"
            | "repeat"
            | "return"
            | "then"
            | "true"
            | "until"
            | "while"
    )
}

/// `LIMIT`, `MAX_2`: the names whose computed values are constants, too.
fn is_capital(name: &str) -> bool {
    name.len() > 1
        && name.starts_with(|ch: char| ch.is_ascii_uppercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&token| &self.toks[token])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index)
            .and_then(|token| self.text.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn end_of(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    /// The end of what was read last.
    fn end(&self) -> usize {
        self.end_of(self.pos.saturating_sub(1))
    }

    fn line_of(&self, index: usize) -> u32 {
        self.tok(index).map_or(0, |token| token.line)
    }

    fn sign_is(&self, index: usize, sign: &str) -> bool {
        self.kind(index) == Some(Tok::Punct) && self.text_of(index) == sign
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.kind(index) == Some(Tok::Word) && self.text_of(index) == word
    }

    fn at(&self, sign: &str) -> bool {
        self.sign_is(self.pos, sign)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.at(sign);
        self.pos += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    fn is_name(&self, index: usize) -> bool {
        self.kind(index) == Some(Tok::Word) && !is_keyword(self.text_of(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// A comment stands directly in front of this token.
    fn comment_before(&self, index: usize) -> bool {
        let token = self.sig.get(index).copied().unwrap_or(self.toks.len());
        let before = index.checked_sub(1).map_or(0, |last| self.sig[last] + 1);
        token > before
    }

    /// The function that an inner value closes with also closes the brackets around it, unless a
    /// comment follows it.
    fn closing(&self, head: Option<usize>) -> Option<usize> {
        head.filter(|_| !self.comment_before(self.pos))
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(());
        }
        let result = read(self);
        self.depth -= 1;
        result
    }

    /// Reads what never runs, such as `typeof(row)` in a type, and keeps none of its facts.
    fn unexecuted<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let known = (
            self.defs.len(),
            self.refs.len(),
            self.reads.len(),
            self.imports.len(),
            self.envs.len(),
            self.steps.len(),
        );
        let functions = std::mem::take(&mut self.functions);
        let result = read(self);
        self.defs.truncate(known.0);
        self.refs.truncate(known.1);
        self.reads.truncate(known.2);
        self.imports.truncate(known.3);
        self.envs.truncate(known.4);
        self.steps.truncate(known.5);
        self.functions = functions;
        result
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        self.statements(Place::File)?;
        (self.pos == self.sig.len()).then_some(()).ok_or(())
    }

    /// A word that closes a block, or the end of the file.
    fn closes(&self) -> bool {
        self.pos >= self.sig.len()
            || ["end", "else", "elseif", "until"]
                .iter()
                .any(|word| self.at_word(word))
    }

    /// The statements in front of the word that closes them. Returns the definition that is the
    /// only statement: the comments in front of the block describe it then.
    fn statements(&mut self, place: Place) -> Bail<Option<usize>> {
        let first = self.pos;
        let mut count = 0;
        let mut alone = None;
        while !self.closes() {
            let at = self.pos;
            alone = self.deeper(|skim| skim.statement(place))?;
            count += 1;
            if let Some(index) = alone {
                self.defs[index].above =
                    (place == Place::File || at != first).then_some((at.checked_sub(1), at));
            }
            // Nothing follows `return`.
            if self.word_is(at, "return") {
                break;
            }
        }
        if count != 1 || place == Place::File {
            return Ok(None);
        }
        if let Some(index) = alone {
            self.defs[index].above = Some((first.checked_sub(1), first));
        }
        Ok(alone)
    }

    /// Statements with a scope of their own: where they start and the lonely definition.
    fn block(&mut self) -> Bail<(Option<usize>, Option<usize>)> {
        if self.closes() {
            return Ok((None, None));
        }
        let start = self.byte_of(self.pos);
        self.steps.push(Step::Block);
        let alone = self.statements(Place::Block)?;
        self.steps.push(Step::BlockEnd(self.end()));
        Ok((Some(start), alone))
    }

    /// One statement, and its definition when it is one.
    fn statement(&mut self, place: Place) -> Bail<Option<usize>> {
        if self.eat(";") {
            return Ok(None);
        }
        if self.eat("::") {
            self.name()?;
            self.expect("::")?;
            return Ok(None);
        }
        self.attributes()?;
        let start = self.pos;
        if self.kind(start) != Some(Tok::Word) {
            return self.call_or_assignment(place);
        }
        match self.text_of(start) {
            "local" => return self.declaration(place),
            "function" => return self.function(start).map(Some),
            "return" => self.returns(place)?,
            "if" => self.condition()?,
            "for" => self.for_loop()?,
            "while" => {
                let holds = self.binds(start + 1);
                if holds {
                    self.steps.push(Step::Loop);
                }
                self.steps.push(Step::Branch);
                self.pos += 1;
                self.head()?;
                self.expect_word("do")?;
                self.block()?;
                self.expect_word("end")?;
                self.steps.push(Step::BranchEnd(self.end()));
                if holds {
                    self.steps.push(Step::LoopEnd(self.end()));
                }
            }
            "repeat" => {
                self.pos += 1;
                self.steps.push(Step::Loop);
                self.statements(Place::Block)?;
                self.expect_word("until")?;
                self.expression()?;
                self.steps.push(Step::LoopEnd(self.end()));
            }
            "do" => {
                self.pos += 1;
                let (_, alone) = self.block()?;
                self.expect_word("end")?;
                return Ok(alone.filter(|_| self.encloses(start, self.pos - 1)));
            }
            "break" => self.pos += 1,
            // LuaJIT and Lua 5.1 take `goto` for a name elsewhere.
            "goto" if self.is_name(start + 1) => self.pos += 2,
            "goto" => {
                super::beyond_grammar();
                return self.call_or_assignment(place);
            }
            "continue" if !self.goes_on(start + 1) => {
                super::beyond_grammar();
                self.pos += 1;
            }
            "global"
                if self.is_name(start + 1)
                    || self.word_is(start + 1, "function")
                    || self.sign_is(start + 1, "<")
                    || self.sign_is(start + 1, "*") =>
            {
                return self.declaration(place);
            }
            "const" if self.names_type(start + 1) => {
                super::beyond_grammar();
                return self.declaration(place);
            }
            "export"
                if ["local", "const", "function"]
                    .iter()
                    .any(|word| self.word_is(start + 1, word))
                    && self.names_type(start + 2) =>
            {
                super::beyond_grammar();
                self.pos += 1;
                let index = if self.at_word("function") {
                    Some(self.function(start + 1)?)
                } else {
                    self.declaration(place)?
                };
                if let Some(index) = index {
                    self.defs[index].start = self.byte_of(start);
                }
                return Ok(index);
            }
            "type" if self.names_type(start + 1) => self.type_declaration()?,
            "export" if self.word_is(start + 1, "type") && self.names_type(start + 2) => {
                self.pos += 1;
                self.type_declaration()?;
            }
            _ => return self.call_or_assignment(place),
        }
        Ok(None)
    }

    /// No comment stands beside the only statement between the words at `open` and `close`, and it
    /// starts on the line of the first, so the comments above that word describe it.
    fn encloses(&self, open: usize, close: usize) -> bool {
        let first = open + 1;
        self.line_of(open) == self.line_of(first)
            && !self.comment_before(first)
            && !self.comment_before(close)
    }

    /// The token goes on with the name in front of it: `continue = 1`, `continue()`.
    fn goes_on(&self, index: usize) -> bool {
        match self.kind(index) {
            Some(Tok::Str | Tok::RawStr) => true,
            Some(Tok::Punct) => {
                let sign = self.text_of(index);
                matches!(sign, "." | "," | ":" | "[" | "(" | "{")
                    || sign.ends_with('=') && sign != "=="
            }
            _ => false,
        }
    }

    /// `if a then .. elseif b then .. else .. end`
    fn condition(&mut self) -> Bail<()> {
        let from = self.steps.len();
        self.steps.push(Step::Branch);
        let mut holds = false;
        loop {
            self.pos += 1;
            holds |= self.binds(self.pos);
            self.head()?;
            self.expect_word("then")?;
            self.block()?;
            if !self.at_word("elseif") {
                break;
            }
            self.steps.push(Step::Arm(self.byte_of(self.pos), false));
        }
        if self.at_word("else") {
            let start = self.pos;
            self.steps.push(Step::Arm(self.byte_of(start), true));
            self.pos += 1;
            let (_, alone) = self.block()?;
            if let Some(index) = alone.filter(|_| self.encloses(start, self.pos)) {
                self.defs[index].above = Some((start.checked_sub(1), start));
            }
        }
        self.expect_word("end")?;
        self.steps.push(Step::BranchEnd(self.end()));
        if holds {
            self.steps.insert(from, Step::Loop);
            self.steps.push(Step::LoopEnd(self.end()));
        }
        Ok(())
    }

    /// `local` or `const` of Luau at the start of a condition.
    fn binds(&self, index: usize) -> bool {
        self.word_is(index, "local") || self.word_is(index, "const") && self.is_name(index + 1)
    }

    /// A condition, or `local row = rows.next()` of Luau, which holds for the whole statement.
    fn head(&mut self) -> Bail<()> {
        if self.binds(self.pos) {
            super::beyond_grammar();
            return self.declaration(Place::Block).map(|_| ());
        }
        self.expression().map(|_| ())
    }

    /// `for i = 1, 10, 2 do .. end`, `for key, value in pairs(rows) do .. end`
    fn for_loop(&mut self) -> Bail<()> {
        self.pos += 1;
        self.steps.push(Step::Loop);
        let first = self.name()?;
        self.annotation()?;
        if self.eat("=") {
            self.expression()?;
            self.expect(",")?;
            self.expression()?;
            if self.eat(",") {
                self.expression()?;
            }
            self.steps
                .push(Step::Counter(self.text_of(first), self.end()));
        } else {
            let mut names: SmallVec<[&'a str; 4]> = SmallVec::new();
            names.push(self.text_of(first));
            while self.eat(",") {
                let name = self.name()?;
                names.push(self.text_of(name));
                self.annotation()?;
            }
            self.expect_word("in")?;
            self.values()?;
            self.steps.push(Step::Names(names, self.end()));
        }
        self.expect_word("do")?;
        self.block()?;
        self.expect_word("end")?;
        self.steps.push(Step::LoopEnd(self.end()));
        Ok(())
    }

    fn returns(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        let first = self.pos;
        let mut values = SmallVec::new();
        if !self.closes() && !self.at(";") {
            values = self.values()?;
        }
        self.eat(";");
        if let Some(value) = values.first() {
            let nothing = matches!(self.text_of(first), "nil" | "false")
                && matches!(value.form, Form::Other | Form::Literal);
            if !nothing {
                self.steps.push(Step::Returned(value.given));
            }
        }
        if place != Place::File {
            return Ok(());
        }
        // A comment behind it hides the statement from the scopes, on both paths.
        if !self.comment_before(self.sig.len()) {
            let name = match values.first().map(|value: &Expr| value.form) {
                Some(Form::Name(name)) if !self.comment_before(first) => Some(self.text_of(name)),
                _ => None,
            };
            self.returned = Some((self.byte_of(start), name));
        }
        if let [value] = values.as_slice()
            && matches!(value.form, Form::Table(_))
        {
            self.function_fields(first, Some(start));
        }
        Ok(())
    }

    /// The functions of a table that a local of the file or its `return` holds. `open` is the
    /// token of the brace.
    fn function_fields(&mut self, open: usize, returned: Option<usize>) {
        let functions = std::mem::take(&mut self.functions);
        for field in functions.fields {
            let line = self.line_of(field.start);
            let above = if !functions.alone || self.line_of(open) != line {
                (Some(field.behind), field.start)
            } else {
                match returned {
                    Some(word) if !self.comment_before(open) && self.line_of(word) == line => {
                        (word.checked_sub(1), word)
                    }
                    _ => (open.checked_sub(1), open),
                }
            };
            self.defs.push(RawDef {
                start: self.byte_of(field.start),
                end: field.end,
                name: self.text_of(field.name),
                kind: SymKind::Fn,
                body: None,
                head: Some(field.head),
                above: Some(above),
            });
        }
    }

    fn define(&mut self, start: usize, name: usize, kind: SymKind, head: Option<usize>) -> usize {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end(),
            name: self.text_of(name),
            kind,
            body: None,
            head,
            above: None,
        });
        self.defs.len() - 1
    }

    /// `function M.rows:open(a) .. end`, `local function open(a) .. end`; `start` is its first
    /// token and the current one is `function`.
    fn function(&mut self, start: usize) -> Bail<usize> {
        self.pos += 1;
        let first = self.name()?;
        let (mut last, mut parts) = (first, 1);
        if start + 1 == first {
            while self.eat(".") {
                last = self.name()?;
                parts += 1;
            }
            if self.eat(":") {
                last = self.name()?;
                parts += 1;
            }
        }
        let target = match parts {
            1 => Target::Name(self.text_of(first)),
            2 => Target::Member(Some(self.text_of(first)), self.text_of(last)),
            _ => Target::Member(None, self.text_of(last)),
        };
        self.steps.push(Step::Declared {
            start: self.byte_of(start),
            name_end: self.end(),
            local: self.word_is(start, "local"),
            target,
        });
        let body = self.function_body(start)?;
        let index = self.define(start, last, SymKind::Fn, None);
        self.defs[index].body = body.block;
        Ok(index)
    }

    /// `(a, b, ...) .. end` of the function whose first token is `start`.
    fn function_body(&mut self, start: usize) -> Bail<Body> {
        self.steps.push(Step::Function(self.byte_of(start)));
        if self.at("<") {
            super::beyond_grammar();
            self.type_names()?;
        }
        self.expect("(")?;
        let mut names: SmallVec<[&'a str; 4]> = SmallVec::new();
        while !self.eat(")") {
            if self.eat("...") {
                if self.is_name(self.pos) {
                    names.push(self.text_of(self.pos));
                    self.pos += 1;
                }
                self.annotation()?;
                self.expect(")")?;
                break;
            }
            let name = self.name()?;
            names.push(self.text_of(name));
            self.annotation()?;
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
            if self.at(")") {
                return Err(());
            }
        }
        let parameters = self.end();
        self.steps.push(Step::Names(names, parameters));
        self.annotation()?;
        let (block, _) = self.block()?;
        self.expect_word("end")?;
        self.steps.push(Step::FunctionEnd(self.end()));
        Ok(Body { parameters, block })
    }

    /// `local a <const>, b = 1, 2`, `local function f() end`, and the same behind `global`.
    fn declaration(&mut self, place: Place) -> Bail<Option<usize>> {
        let start = self.pos;
        self.pos += 1;
        if self.at_word("function") {
            return self.function(start).map(Some);
        }
        // `global <const> *`, `local <const> a, b`
        let leading = self.attribute()?;
        if self.word_is(start, "global") && self.eat("*") {
            return Ok(None);
        }
        let mut names: SmallVec<[usize; 4]> = SmallVec::new();
        loop {
            names.push(self.name()?);
            self.attribute()?;
            self.annotation()?;
            if !self.eat(",") {
                break;
            }
        }
        let open = self.pos + 1;
        let values = if self.eat("=") {
            self.values()?
        } else {
            SmallVec::new()
        };
        let mut pairs: SmallVec<[(Target<'a>, Given<'a>); 1]> = SmallVec::new();
        for (index, &name) in names.iter().enumerate() {
            let given = lua::given_at(|index| values.get(index).map(|value| value.given), index);
            pairs.push((Target::Name(self.text_of(name)), given));
        }
        let tables = self.handed();
        self.steps.push(Step::Assign {
            start: self.byte_of(start),
            end: self.end(),
            local: true,
            pairs,
            tables,
        });
        let (Some(first), Some(last)) = (values.first(), values.last()) else {
            return Ok(None);
        };
        let file = place == Place::File;
        let name = names[names.len() - 1];
        let kind = if let ([_], [value], false) = (names.as_slice(), values.as_slice(), leading) {
            match value.form {
                Form::Function => SymKind::Fn,
                Form::Computed if file && is_capital(self.text_of(name)) => SymKind::Const,
                _ if file && value.is_constant() => SymKind::Const,
                _ => return Ok(None),
            }
        } else if file
            && names.len() > 1
            && values.len() > 1
            && first.is_constant()
            && last.is_constant()
        {
            SymKind::Const
        } else {
            return Ok(None);
        };
        let index = self.define(start, name, kind, last.head);
        if names.len() == 1 && matches!(first.form, Form::Table(_)) {
            self.function_fields(open, None);
        }
        Ok(Some(index))
    }

    /// `<const>`, `<close>`
    fn attribute(&mut self) -> Bail<bool> {
        if !self.eat("<") {
            return Ok(false);
        }
        self.name()?;
        self.expect(">")?;
        Ok(true)
    }

    /// `row.name = 1`, `a, b = b, a`, `size += 1` or a call.
    fn call_or_assignment(&mut self, place: Place) -> Bail<Option<usize>> {
        let start = self.pos;
        let first = self.suffixed()?;
        let assignable =
            |target: &Expr| matches!(target.form, Form::Name(_) | Form::Member(_) | Form::Element);
        if self.kind(self.pos) == Some(Tok::Punct)
            && matches!(
                self.text_of(self.pos),
                "+=" | "-=" | "*=" | "/=" | "//=" | "%=" | "^=" | "..="
            )
        {
            super::beyond_grammar();
            assignable(&first).then_some(()).ok_or(())?;
            self.pos += 1;
            self.expression()?;
            let target = self.target(&first);
            self.assign(start, SmallVec::from_buf([(target, Given::Other)]));
            return Ok(None);
        }
        if !self.at("=") && !self.at(",") {
            if first.form != Form::Call {
                return Err(());
            }
            let tables = self.handed();
            if !tables.is_empty()
                || matches!(
                    first.given,
                    Given::MadeMember(..) | Given::Made("setmetatable")
                )
            {
                self.steps.push(Step::Called {
                    end: self.end(),
                    given: first.given,
                    tables,
                });
            }
            return Ok(None);
        }
        let mut targets: SmallVec<[Expr<'a>; 2]> = SmallVec::new();
        targets.push(first);
        while self.eat(",") {
            targets.push(self.suffixed()?);
        }
        targets.iter().all(assignable).then_some(()).ok_or(())?;
        self.expect("=")?;
        let values = self.values()?;
        let mut pairs = SmallVec::new();
        for (index, target) in targets.iter().enumerate() {
            let given = lua::given_at(|index| values.get(index).map(|value| value.given), index);
            pairs.push((self.target(target), given));
        }
        self.assign(start, pairs);
        let ([target], [value]) = (targets.as_slice(), values.as_slice()) else {
            return Ok(None);
        };
        let (name, kind) = match (target.form, value.form) {
            (Form::Name(name) | Form::Member(name), Form::Function) => (name, SymKind::Fn),
            (Form::Name(name), _) if place == Place::File && value.is_constant() => {
                (name, SymKind::Var)
            }
            _ => return Ok(None),
        };
        Ok(Some(self.define(start, name, kind, value.head)))
    }

    fn assign(&mut self, start: usize, pairs: SmallVec<[(Target<'a>, Given<'a>); 1]>) {
        let tables = self.handed();
        self.steps.push(Step::Assign {
            start: self.byte_of(start),
            end: self.end(),
            local: false,
            pairs,
            tables,
        });
    }

    /// The names that the call got which ends here.
    fn handed(&mut self) -> SmallVec<[&'a str; 4]> {
        if self.passed.0 == self.end() {
            std::mem::take(&mut self.passed.1)
        } else {
            SmallVec::new()
        }
    }

    fn target(&self, target: &Expr<'a>) -> Target<'a> {
        match (target.form, target.given) {
            (Form::Name(name), _) => Target::Name(self.text_of(name)),
            (Form::Member(name), Given::Member(table, _)) => {
                Target::Member(Some(table), self.text_of(name))
            }
            (Form::Member(name), _) => Target::Member(None, self.text_of(name)),
            _ => Target::Other,
        }
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    fn values(&mut self) -> Bail<SmallVec<[Expr<'a>; 2]>> {
        let mut values = SmallVec::new();
        loop {
            values.push(self.expression()?);
            if !self.eat(",") {
                return Ok(values);
            }
        }
    }

    fn expression(&mut self) -> Bail<Expr<'a>> {
        self.deeper(Self::operation)
    }

    /// Operands with operators between them. How tightly they bind changes no fact but one:
    /// `-2 ^ 3` is a value behind a sign, `-2 + 3` a sum.
    fn operation(&mut self) -> Bail<Expr<'a>> {
        let (signed, mut expr) = self.operand()?;
        let mut form = if signed { Form::Literal } else { expr.form };
        let (first, mut given) = (expr.given, None);
        while let Some((length, power)) = self.operator() {
            let either = self.at_word("or") && !signed && given.is_none();
            self.pos += length;
            let (right_signed, right) = self.operand()?;
            given = Some(if either && !right_signed {
                lua::either(first, right.given)
            } else {
                Given::Other
            });
            form = if signed && power && form == Form::Literal {
                Form::Literal
            } else {
                Form::Computed
            };
            expr = right;
        }
        if let Some(given) = given {
            expr.given = given;
        } else if signed {
            expr.given = Given::Other;
        }
        expr.form = form;
        Ok(expr)
    }

    /// The number of tokens of the operator here, and whether it is `^`.
    fn operator(&self) -> Option<(usize, bool)> {
        let text = self.text_of(self.pos);
        match self.kind(self.pos)? {
            Tok::Word => matches!(text, "and" | "or").then_some((1, false)),
            Tok::Punct => match text {
                "^" => Some((1, true)),
                ".." | "==" | "~=" | "+" | "-" | "*" | "/" | "//" | "%" | "&" | "|" | "~" => {
                    Some((1, false))
                }
                "<" | ">" => {
                    let next = self.pos + 1;
                    let joined = self.end_of(self.pos) == self.byte_of(next)
                        && (self.sign_is(next, "=") || self.sign_is(next, text));
                    Some((1 + usize::from(joined), false))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// A value behind any number of signs, and whether there are some.
    fn operand(&mut self) -> Bail<(bool, Expr<'a>)> {
        let first = self.pos;
        while self.at_word("not") || self.at("-") || self.at("#") || self.at("~") {
            self.pos += 1;
        }
        let signed = self.pos > first;
        let expr = self.simple()?;
        while self.at("::") && self.casts() {
            super::beyond_grammar();
            self.pos += 1;
            self.a_type()?;
        }
        Ok((signed, expr))
    }

    /// `row :: Row` of Luau and no `::done::` of Lua, which stands in a line of its own or
    /// without blanks. Luau has no labels.
    fn casts(&self) -> bool {
        let sign = self.pos;
        let label = self.is_name(sign + 1) && self.sign_is(sign + 2, "::");
        let apart = self.line_of(sign) != self.line_of(sign - 1)
            || self.end_of(sign) == self.byte_of(sign + 1)
                && self.end_of(sign + 1) == self.byte_of(sign + 2);
        self.path.ends_with(".luau") || !(label && apart)
    }

    fn simple(&mut self) -> Bail<Expr<'a>> {
        let start = self.pos;
        match self.kind(start).ok_or(())? {
            Tok::Number => {
                self.pos += 1;
                Ok(Expr::new(Form::Literal))
            }
            Tok::RawStr => {
                self.pos += 1;
                Ok(Expr::new(Form::Text(start)))
            }
            Tok::Str => self.string(),
            Tok::Word => match self.text_of(start) {
                "nil" => {
                    self.pos += 1;
                    Ok(Expr::new(Form::Other))
                }
                "true" | "false" => {
                    self.pos += 1;
                    Ok(Expr::new(Form::Literal))
                }
                "function" => {
                    self.pos += 1;
                    let body = self.function_body(start)?;
                    Ok(Expr {
                        form: Form::Function,
                        given: Given::Function,
                        head: Some(body.parameters),
                    })
                }
                "if" => self.choice(),
                _ => self.suffixed(),
            },
            Tok::Punct => match self.text_of(start) {
                "..." => {
                    self.pos += 1;
                    Ok(Expr::new(Form::Other))
                }
                "{" => self.table(),
                "@" => {
                    self.attributes()?;
                    if self.at_word("function") {
                        self.simple()
                    } else {
                        Err(())
                    }
                }
                _ => self.suffixed(),
            },
            _ => Err(()),
        }
    }

    /// `"text"`, or a Luau text with values in it.
    fn string(&mut self) -> Bail<Expr<'a>> {
        let start = self.pos;
        if self.text_of(start).starts_with('}') {
            return Err(());
        }
        self.pos += 1;
        if self.text_of(start).starts_with('`') {
            while self.text_of(self.pos - 1).ends_with('{') {
                self.expression()?;
                let next = self.kind(self.pos) == Some(Tok::Str)
                    && self.text_of(self.pos).starts_with('}');
                next.then_some(()).ok_or(())?;
                self.pos += 1;
            }
        }
        Ok(Expr::new(Form::Text(start)))
    }

    /// `if ready then 1 else 2` as a value.
    fn choice(&mut self) -> Bail<Expr<'a>> {
        super::beyond_grammar();
        loop {
            self.pos += 1;
            self.expression()?;
            self.expect_word("then")?;
            self.expression()?;
            if !self.at_word("elseif") {
                break;
            }
        }
        self.expect_word("else")?;
        self.expression()?;
        Ok(Expr::new(Form::Other))
    }

    /// `{ 1, name = 2, [key] = 3 }`
    fn table(&mut self) -> Bail<Expr<'a>> {
        let open = self.pos;
        self.pos += 1;
        let mut functions = Functions::default();
        let (mut count, mut last, mut head) = (0, open, None);
        let mut given = Given::Other;
        let mut linked = SmallVec::new();
        while !self.at("}") {
            let start = self.pos;
            let mut name = None;
            let value = if self.eat("[") {
                if let Form::Name(key) = self.expression()?.form {
                    name = Some(key);
                }
                self.expect("]")?;
                self.expect("=")?;
                self.expression()?
            } else if self.is_name(start) && self.sign_is(start + 1, "=") {
                if self.text_of(start) == "global" {
                    super::beyond_grammar();
                }
                name = Some(start);
                self.pos += 2;
                self.expression()?
            } else {
                self.expression()?
            };
            if let (Some(name), Form::Function, Some(head)) = (name, value.form, value.head) {
                functions.fields.push(FunctionField {
                    start,
                    name,
                    end: self.end(),
                    head,
                    behind: last,
                });
            }
            if name.is_some_and(|name| self.text_of(name) == "__index") {
                given = match value.given {
                    Given::Name(table) => Given::Indexed(table),
                    _ => Given::Other,
                };
            }
            if let (true, Form::Name(table)) = (name.is_some(), value.form) {
                linked.push(self.text_of(table));
            }
            if name.is_some_and(|name| self.text_of(name) == "__call")
                && value.form == Form::Function
            {
                self.steps.push(Step::Callable);
            }
            count += 1;
            last = self.pos - 1;
            head = value.head;
            if !self.eat(",") && !self.eat(";") {
                break;
            }
        }
        // Comments behind the last field: more tokens than the separator lie between.
        let commented = self
            .sig
            .get(self.pos)
            .is_some_and(|&close| close - self.sig[last] > self.pos - last);
        self.expect("}")?;
        functions.alone = count == 1 && !commented && !self.comment_before(open + 1);
        self.functions = functions;
        self.linked = linked;
        Ok(Expr {
            form: Form::Table(count > 0),
            given,
            head: head.filter(|_| !commented),
        })
    }

    fn read(&mut self, name: usize) {
        // `self` is the receiver of a method, which no parameter list names.
        if self.text_of(name) != "self"
            && let Some(&token) = self.tok(name)
        {
            self.reads.push(token);
        }
    }

    /// A name or a value in brackets with everything behind it: `rows[1].open("x"):close()`.
    fn suffixed(&mut self) -> Bail<Expr<'a>> {
        let start = self.pos;
        // The name in front, which is read unless the path that starts with it is called.
        let mut owner = None;
        let mut expr = if self.eat("(") {
            let inner = self.expression()?;
            let head = self.closing(inner.head);
            self.expect(")")?;
            Expr {
                head,
                ..Expr::new(Form::Computed)
            }
        } else {
            let name = self.name()?;
            if self.text_of(name) == "global" {
                super::beyond_grammar();
            }
            owner = Some(name);
            Expr {
                given: Given::Name(self.text_of(name)),
                ..Expr::new(Form::Name(name))
            }
        };
        let mut object = "";
        loop {
            let end = self.end();
            if self.eat(".") {
                let name = self.name()?;
                let field = self.text_of(name);
                object = &self.text[self.byte_of(start)..end];
                expr = Expr {
                    given: match expr.given {
                        Given::Name(table) => Given::Member(table, field),
                        Given::Loaded(spec) => Given::LoadedMember(spec, field),
                        _ => Given::Other,
                    },
                    ..Expr::new(Form::Member(name))
                };
            } else if self.eat("[") {
                if let Some(name) = owner.take() {
                    self.read(name);
                }
                let key = self.expression()?;
                let head = self.closing(key.head);
                self.expect("]")?;
                let given = match expr.given {
                    Given::Name(table) if !matches!(key.form, Form::Text(_) | Form::Literal) => {
                        Given::Entry(table)
                    }
                    _ => Given::Other,
                };
                expr = Expr {
                    form: Form::Element,
                    given,
                    head,
                };
            } else if self.eat(":") {
                owner = None;
                let name = self.name()?;
                if self.typed_call() {
                    self.instantiation()?;
                }
                let list = self.arguments()?;
                let object = &self.text[self.byte_of(start)..end];
                self.call(name, Some(object), list.count);
                expr = Expr {
                    form: Form::Call,
                    given: lua::method_of(expr.given, self.text_of(name)),
                    head: list.head,
                };
            } else if self.path.ends_with(".luau") && self.typed_call() {
                self.instantiation()?;
            } else if self.at_arguments() {
                owner = None;
                let list = self.arguments()?;
                match expr.form {
                    Form::Name(name) => self.call(name, None, list.count),
                    Form::Member(name) => self.call(name, Some(object), list.count),
                    _ => {}
                }
                let given = self.called(start, expr.given, &list);
                self.passed = (self.end(), list.tables);
                expr = Expr {
                    form: Form::Call,
                    given,
                    head: list.head,
                };
            } else {
                break;
            }
        }
        if let Some(name) = owner {
            self.read(name);
        }
        Ok(expr)
    }

    fn call(&mut self, name: usize, object: Option<&'a str>, count: usize) {
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name,
            qualifier: object,
            arity: u8::try_from(count).unwrap_or(NO_ARITY - 1),
        });
    }

    /// What a call makes; notes `require "x"` and `os.getenv("X")`.
    fn called(&mut self, start: usize, callee: Given<'a>, list: &Arguments<'a>) -> Given<'a> {
        match callee {
            Given::Name("require") => {
                if let Some(spec) = list.text {
                    self.imports.push(Import {
                        spec: engine::unquote(spec).into(),
                        line: self.line_of(start),
                        ..Import::default()
                    });
                }
                let written = &self.text[self.end_of(start)..self.end()];
                match list.first {
                    Some(spec) => Given::Loaded(spec),
                    None => lua::beside(self.text, written)
                        .map_or(Given::Made("require"), Given::Beside),
                }
            }
            Given::Name("pcall") if list.loads && list.count == 2 => {
                list.text.map_or(Given::Made("pcall"), Given::Tried)
            }
            Given::Name("setmetatable") if list.count == 2 => match list.class {
                Some(Given::Name(table) | Given::Indexed(table)) => Given::Object(table),
                Some(Given::Loaded(spec)) => Given::ObjectOf(spec),
                _ => Given::Made("setmetatable"),
            },
            Given::Name(name) => Given::Made(name),
            Given::Member(table, field) => {
                if let ("os", "getenv", false, Some(name)) =
                    (table, field, list.commented, list.first)
                {
                    self.envs.push((engine::unquote(name), self.byte_of(start)));
                }
                Given::MadeMember(table, field)
            }
            Given::LoadedMember(spec, field) => Given::MadeLoaded(spec, field),
            made => lua::call_of(made),
        }
    }

    /// `<<number, T...>>`
    fn instantiation(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.pos += 2;
        while !self.eat(">") {
            self.a_type()?;
            if !self.eat(",") {
                self.expect(">")?;
                break;
            }
        }
        self.expect(">")
    }

    /// `<<` directly behind a callee of Luau.
    fn typed_call(&self) -> bool {
        let next = self.pos + 1;
        self.path.ends_with(".luau")
            && self.at("<")
            && self.sign_is(next, "<")
            && self.end_of(self.pos) == self.byte_of(next)
    }

    fn at_arguments(&self) -> bool {
        match self.kind(self.pos) {
            Some(Tok::RawStr) => true,
            // `}` goes on with the Luau text around this value.
            Some(Tok::Str) => !self.text_of(self.pos).starts_with('}'),
            Some(Tok::Punct) => self.at("(") || self.at("{"),
            _ => false,
        }
    }

    /// `(a, "b")`, `"b"`, `{ b }`
    fn arguments(&mut self) -> Bail<Arguments<'a>> {
        let mut list = Arguments::default();
        if !self.eat("(") {
            self.at_arguments().then_some(()).ok_or(())?;
            let argument = self.deeper(Self::simple)?;
            list.count = 1;
            list.first = self.content(argument.form);
            list.text = list.first;
            list.head = argument.head;
            if matches!(argument.form, Form::Table(_)) {
                list.tables = std::mem::take(&mut self.linked);
            }
            return Ok(list);
        }
        list.commented = self.comment_before(self.pos);
        if self.eat(")") {
            return Ok(list);
        }
        loop {
            let argument = self.expression()?;
            if let Form::Name(name) = argument.form {
                list.loads |= list.count == 0 && self.text_of(name) == "require";
                self.refs.push(RawRef {
                    kind: RefKind::Value,
                    name,
                    qualifier: None,
                    arity: NO_ARITY,
                });
            }
            list.class = Some(argument.given);
            match argument.form {
                Form::Name(name) => list.tables.push(self.text_of(name)),
                Form::Table(_) => list.tables.append(&mut self.linked),
                _ => {}
            }
            let text = self.content(argument.form);
            if list.count == 0 {
                list.first = text;
            }
            list.text = text.or(list.text);
            list.count += 1;
            if !self.eat(",") {
                list.head = self.closing(argument.head);
                self.expect(")")?;
                return Ok(list);
            }
        }
    }

    /// The content of a plain text. The grammar has none in `""`.
    fn content(&self, form: Form) -> Option<&'a str> {
        let Form::Text(index) = form else {
            return None;
        };
        let text = self.text_of(index);
        let content = lua_tokens::content(text);
        let plain =
            self.kind(index) == Some(Tok::RawStr) || !content.is_empty() && !text.starts_with('`');
        plain.then_some(content)
    }
}

// ---- Luau ----

impl Skim<'_> {
    /// `@native`, `@[deprecated { use = "open" }]` in front of a function.
    fn attributes(&mut self) -> Bail<()> {
        while self.eat("@") {
            super::beyond_grammar();
            if !self.eat("[") {
                self.name()?;
                continue;
            }
            loop {
                self.name()?;
                if self.at_arguments() {
                    self.unexecuted(|skim| skim.arguments().map(|_| ()))?;
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect("]")?;
        }
        Ok(())
    }

    fn names_type(&self, index: usize) -> bool {
        self.is_name(index) || self.word_is(index, "function")
    }

    /// `type Row<T> = { value: T }`, `type function pick(kind) .. end`
    fn type_declaration(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.pos += 1;
        if self.eat_word("function") {
            let name = self.name()?;
            return self.unexecuted(|skim| skim.function_body(name).map(|_| ()));
        }
        self.name()?;
        if self.at("<") {
            self.type_names()?;
        }
        self.expect("=")?;
        self.a_type()
    }

    /// `: Row` behind a name or a list of parameters.
    fn annotation(&mut self) -> Bail<()> {
        if !self.eat(":") {
            return Ok(());
        }
        super::beyond_grammar();
        self.a_type()
    }

    /// `<T, U = string, V...>` of a declaration.
    fn type_names(&mut self) -> Bail<()> {
        self.expect("<")?;
        while !self.eat(">") {
            self.name()?;
            self.eat("...");
            if self.eat("=") {
                self.a_type()?;
            }
            if !self.eat(",") {
                return self.expect(">");
            }
        }
        Ok(())
    }

    /// `Row?`, `A | B & C`, `(Row) -> ()`, `...number`
    fn a_type(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            if !skim.eat("|") {
                skim.eat("&");
            }
            loop {
                skim.simple_type()?;
                while skim.eat("?") {}
                if !skim.eat("|") && !skim.eat("&") {
                    return Ok(());
                }
            }
        })
    }

    fn simple_type(&mut self) -> Bail<()> {
        if self.eat("...") {
            return self.a_type();
        }
        if self.eat("{") {
            return self.table_type();
        }
        if self.at("<") {
            self.type_names()?;
            self.at("(").then_some(()).ok_or(())?;
        }
        if self.eat("(") {
            while !self.eat(")") {
                if self.is_name(self.pos) && self.sign_is(self.pos + 1, ":") {
                    self.pos += 2;
                }
                self.a_type()?;
                if !self.eat(",") {
                    self.expect(")")?;
                    break;
                }
            }
            return if self.eat("->") {
                self.a_type()
            } else {
                Ok(())
            };
        }
        match self.kind(self.pos).ok_or(())? {
            Tok::Str | Tok::RawStr => self.pos += 1,
            Tok::Word if ["nil", "true", "false"].contains(&self.text_of(self.pos)) => {
                self.pos += 1;
            }
            _ => {
                let name = self.name()?;
                if self.text_of(name) == "typeof" && self.eat("(") {
                    self.unexecuted(|skim| skim.expression().map(|_| ()))?;
                    return self.expect(")");
                }
                while self.eat(".") {
                    self.name()?;
                }
                if self.eat("<") {
                    while !self.eat(">") {
                        self.a_type()?;
                        if !self.eat(",") {
                            self.expect(">")?;
                            break;
                        }
                    }
                }
                self.eat("...");
            }
        }
        Ok(())
    }

    /// `{ Row }`, `{ [string]: Row, read name: string }` behind its brace.
    fn table_type(&mut self) -> Bail<()> {
        while !self.eat("}") {
            if ["read", "write"].contains(&self.text_of(self.pos))
                && (self.is_name(self.pos + 1) || self.sign_is(self.pos + 1, "["))
            {
                self.pos += 1;
            }
            if self.eat("[") {
                self.a_type()?;
                self.expect("]")?;
                self.expect(":")?;
            } else if self.is_name(self.pos) && self.sign_is(self.pos + 1, ":") {
                self.pos += 2;
            }
            self.a_type()?;
            if !self.eat(",") && !self.eat(";") {
                return self.expect("}");
            }
        }
        Ok(())
    }
}

// ---- facts ----

impl Skim<'_> {
    fn comments_in(
        &self,
        tokens: std::ops::Range<usize>,
    ) -> impl DoubleEndedIterator<Item = &Token> {
        self.toks[tokens]
            .iter()
            .filter(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
    }

    fn slice(&self, token: &Token) -> &str {
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    /// The comment lines directly above a definition, as the engine takes them.
    fn doc(&self, def: &RawDef, line_at: impl Fn(usize) -> u32) -> String {
        let Some((from, at)) = def.above else {
            return String::new();
        };
        let mut expected = self.line_of(at);
        let from = from.map_or(0, |index| self.sig[index] + 1);
        let mut lines: Vec<String> = Vec::new();
        for comment in self.comments_in(from..self.sig[at]).rev() {
            let end_line = line_at(comment.end as usize - 1);
            if end_line + 1 < expected {
                break;
            }
            let start = comment.start as usize;
            if !engine::trails_code(self.text.as_bytes(), start, end_line, expected) {
                lines.push(super::strip_comment(self.slice(comment)));
            }
            expected = comment.line;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file. The engine finds none behind a `#!` line.
    fn file_doc(&self) -> String {
        let bytes = self.text.as_bytes();
        if bytes.get(lua_tokens::first_byte(bytes)) == Some(&b'#') {
            return String::new();
        }
        let first = self.sig.first().copied().unwrap_or(self.toks.len());
        let lines: Vec<String> = self
            .comments_in(0..first)
            .map(|comment| super::strip_comment(self.slice(comment)))
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    fn signature(&self, def: &RawDef) -> String {
        let text = |end: usize| self.text.get(def.start..end).unwrap_or_default();
        let tidy = |text: &str| engine::tidy_brackets(&facts::normalize_space(text));
        let written = match (def.head, def.body) {
            (Some(head), _) => tidy(text(head)),
            (None, body) => {
                let raw = match body {
                    Some(body) => text(body),
                    None => {
                        let whole = text(def.end);
                        whole.split(['{', '\n']).next().unwrap_or_default()
                    }
                };
                tidy(raw)
                    .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .to_owned()
            }
        };
        facts::clip(&engine::compact_parameters(&written, def.name, 160), 160)
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let mut line_starts: Vec<usize> = vec![0];
        line_starts.extend(memchr::memchr_iter(b'\n', self.text.as_bytes()).map(|at| at + 1));
        let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
        let spans: Vec<(usize, usize)> = self.defs.iter().map(|def| (def.start, def.end)).collect();
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut around: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while around.last().is_some_and(|&top| spans[top].1 <= def.start) {
                around.pop();
            }
            let parent = around.last().copied();
            around.push(index);
            let definition = Definition {
                node_kind: "",
                kind: def.kind,
                name: def.name,
                text: self.text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited: 0,
                parent: parent.map(|at| (symbols[at].kind(), symbols[at].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context);
            symbols.push(Symbol {
                kind: Some(def.kind),
                name: def.name.into(),
                parent: parent.and_then(|at| u32::try_from(at).ok()),
                line: line_at(def.start),
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.signature(def).into(),
                doc: self.doc(def, line_at).into(),
                exported,
                flags,
                ..Symbol::default()
            });
        }
        let scope_of = |byte: usize| -> Option<u32> {
            let mut candidate = spans
                .partition_point(|&(start, _)| start <= byte)
                .checked_sub(1)?;
            while byte >= spans[candidate].1 {
                candidate = symbols[candidate].parent? as usize;
            }
            u32::try_from(candidate).ok()
        };
        let functions: FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Fn)
            .map(|symbol| symbol.name.as_str())
            .collect();
        let mut refs: Vec<Ref> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            let name = self.text_of(raw.name);
            if raw.qualifier.is_none() && (self.hooks.builtin)(name) && !functions.contains(name) {
                continue;
            }
            let byte = self.byte_of(raw.name);
            refs.push(Ref {
                kind: raw.kind,
                name: name.into(),
                qualifier: raw.qualifier.map(|object| {
                    Name::from(facts::clip_space(object, facts::QUALIFIER_TEXT_BUDGET))
                }),
                scope: scope_of(byte),
                line: self.line_of(raw.name),
                byte: u32::try_from(byte).unwrap_or(NO_BYTE),
                arity: raw.arity,
            });
        }
        refs.sort_unstable_by_key(|reference| reference.byte);
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .filter(|(name, _)| !name.is_empty())
            .map(|&(name, byte)| EnvRead {
                name: name.to_owned(),
                scope: scope_of(byte),
                line: line_at(byte),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                symbols,
                imports,
                refs,
                envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-lua"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives a Lua file.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Lua, path, Some(source))
                .expect("Lua pack");
        let reads = crate::extract::tree_reads::hook(FileType::Lua).expect("reads of Lua");
        let post_parse = [
            reads,
            crate::extract::lang::lua::scope_bindings,
            crate::extract::sql::post_parse,
        ];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        )
    }

    fn read(path: &str, source: &str) -> Option<Parsed> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Lua, path, Some(source.as_bytes()))
                .expect("Lua pack");
        super::extract(path, source.as_bytes(), false, true, &pack.hooks)
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Lua, path, Some(source))
                .expect("Lua pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const FIXTURES: &[(&str, &str)] = &[
        ("empty.lua", ""),
        (
            "module.lua",
            "-- Sells rows.\nlocal M = {}\nlocal json = require(\"json\").decode\n\n-- Opens it. Twice.\nfunction M.open(a, ...)\n  return json(a, ...)\nend\n\nfunction M:close()\n  self.row = nil\nend\n\nfunction Other.a.b() end\nreturn M\n",
        ),
        (
            "constants.lua",
            "local LIMIT <const> = 5 -- of all\nlocal LOW, HIGH = 1, 9\nlocal SUM = LIMIT + 1\nlocal sum = LIMIT + 1\nlocal neg = -2 ^ 2\nlocal NAMES = { \"a\", 'b' }\nmode = [[x]]\nlocal none = nil\nprint(LIMIT, HIGH, mode)\n",
        ),
        (
            "values.lua",
            "local open = function(a) return a end\nopen = function() end\nM.shut = function(b) end\nlocal function f()\n  -- inner\n  local g = function() end\n  x = function() end\nend\n",
        ),
        (
            "fields.lua",
            "local T = {\n  -- Adds.\n  add = function(a, b) return a + b end, -- one\n  size = 3,\n  [key] = function() end,\n}\n-- Gives.\nreturn { get = function(x) end }\n",
        ),
        (
            "tables.lua",
            "local T = { 1; 2, a = { b = 1 }, [T] = 3, [\"c\"] = f{ x }, last = function(p) end }\nreturn { one = function() end, two = 2 }\n",
        ),
        (
            "flow.lua",
            "local x, y = 1, 2\nif x == 1 then y = a.b elseif x ~= 2 then y = c else y = d end\nwhile y < 3 and not x do y = y + 1 break end\nrepeat local z = f(y) until z >= #x\ndo local x = 5 g(x) end\nh(x, y)\n",
        ),
        (
            "loops.lua",
            "for i = 1, 10, 2 do f(i) end\nfor k, v in pairs(t) do\n  if v then goto next end\n  t[k] = v\n  ::next::\nend\nreturn\n",
        ),
        (
            "calls.lua",
            "a.b.c(1, x)\na:b\"s\":c{ 1 }\na[i].b(function(q) return q, i end)\nf(x)(y)\n(f or g)[[z]]\nlocal p = os.getenv(\"HOME\") .. os.getenv 'SHELL'\nx, a.y, b[1] = 1, 2\n",
        ),
        (
            "loaded.lua",
            "local xml = require \"pl.xml\"\nlocal new = xml.new\nlocal doc = xml.new(\"top\")\nlocal date = new()\ndoc:add(1)\ndate.show()\nnew(2)\nxml.new 'a' : tag 'b'\nd = Date()\nd:next()\n",
        ),
        (
            "closures.lua",
            "local f = one\nlocal function run() f() end\nf = two\nif c then f = three end\nrun()\nlocal function deep(f) return function() f() end end\n",
        ),
        (
            "exports.lua",
            "local M = {}\nlocal function a() end\nlocal function b() end\nM.a = a\nN.c = function() end\nreturn M\n",
        ),
        (
            "numbers.lua",
            "local a = { 0xA.8p1, .5e-3, 3., 0b11, 7ULL, 2i }\nlocal b = 1 << 2 >> 3 & 4 | ~5 ~ 6 // 7 % 8\nlocal s = \"\\65\\x41\\u{41}\\z\n  b\\\n\"\n",
        ),
        (
            "shebang.lua",
            "#!/usr/bin/env lua\n-- Not the text of the file.\nlocal N = 1\n--[==[ a\n]] ]==]\nf(N)\n",
        ),
        (
            "alone.lua",
            "function f()\n  -- only\n  local function g() end\nend\n-- outer\ndo local function h() end end\nif a then else local function i() end end\n",
        ),
        (
            "global.lua",
            "global X <const> = 5\nglobal function f() end\nglobal <const> *\nf(X)\n",
        ),
        (
            "sql.lua",
            "local q = \"SELECT id FROM rows\" -- 'SELECT id FROM none'\ndb:query([[DELETE FROM rows]])\n",
        ),
    ];

    const GIVEN_UP: &[(&str, &str)] = &[
        ("x.lua", "x = 1 +\n"),
        ("x.lua", "f(a,)\n"),
        ("x.lua", "local s = \"open\n"),
        ("x.lua", "if a then\n"),
        ("x.lua", "return 1 f()\n"),
        ("x.lua", "a.b\n"),
        ("x.lua", "x = 1..2\n"),
        ("x.lua", "x = f(end)\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for (path, source) in GIVEN_UP {
            if check(path, source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=<.,:-", check)
    }

    /// Forms that the grammar rejects still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for (path, source) in [
            ("a.luau", "local x: Map<string, Array<number>>= load()\n"),
            ("a.luau", "local x = load() :: any :: Row\n"),
            (
                "a.luau",
                "type Row<T> = { read a: T, [string]: (T) -> ...T }\nload()\n",
            ),
            (
                "a.luau",
                "export type A = typeof(gone()) | \"b\" & C.D?\nload()\n",
            ),
            ("a.luau", "const x: Row = load()\nexport const y = 1\n"),
            ("a.luau", "export local x, y = load()\n"),
            (
                "a.luau",
                "if local x = load() then elseif local y: T = x then end\n",
            ),
            ("a.luau", "while local x: T? = load() do end\n"),
            ("a.luau", "if const x = rows:load<<Row>>(1) then end\n"),
            ("a.luau", "load<<Row, Map<string>>>(1)\n"),
            ("a.luau", "size += load()\nname ..= \"x\"\n"),
            ("a.luau", "for i: number, v: T? in load() do continue end\n"),
            (
                "a.luau",
                "local x = if a then load() elseif b then 2 else 3\n",
            ),
            ("a.luau", "local x = `a{load()}b{ {1} }`\n"),
            (
                "a.luau",
                "@native local function f<T, U...>(a: T, ...: U...): () load() end\n",
            ),
            ("a.luau", "type function t(a) gone() end\nload(1_000)\n"),
            ("a.lua", "local x = \"\\-\" .. load()\n"),
            ("a.lua", "goto = load()\n"),
            ("a.lua", "global = load()\n"),
            ("a.lua", "local x = 1ull load()\n"),
        ] {
            let parsed = read(path, source).ok_or_else(|| format!("given up: {source}"))?;
            let calls: Vec<&str> = parsed
                .facts
                .refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Call)
                .map(|reference| reference.name.as_str())
                .collect();
            if calls != ["load"] {
                return Err(format!("{source}: {calls:?}"));
            }
        }
        Ok(())
    }

    /// A label of Lua behind a value is no Luau type.
    #[test]
    fn labels_are_no_casts() -> Result<(), String> {
        for source in [
            "for i = 1, 2 do\n  x = i\n  :: next ::\nend\n",
            "do x = i ::next:: end\n",
        ] {
            if !check("a.lua", source.as_bytes())? {
                return Err(format!("given up: {source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn luau_exports_are_exported() -> Result<(), String> {
        let source = "export function open() end\nexport const LIMIT = 5\nconst Hidden = 1\n";
        let parsed = read("a.luau", source).ok_or("given up")?;
        let known: Vec<(&str, u32, bool)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.line, symbol.exported))
            .collect();
        if known == [("open", 1, true), ("LIMIT", 2, true), ("Hidden", 3, false)] {
            Ok(())
        } else {
            Err(format!("{known:?}"))
        }
    }

    #[test]
    fn luau_functions_are_defined() -> Result<(), String> {
        let source = "-- Opens.\n@native\nfunction M.open<T>(a: T): T\n  return a\nend\n";
        let parsed = read("a.luau", source).ok_or("given up")?;
        let [open] = parsed.facts.symbols.as_slice() else {
            return Err(format!("{:?}", parsed.facts.symbols));
        };
        let known = (open.kind(), open.name.as_str(), open.signature.as_str());
        let expected = (SymKind::Fn, "open", "function M.open<T>(a: T): T");
        if known == expected {
            Ok(())
        } else {
            Err(format!("{known:?}"))
        }
    }

    /// Penlight and the tests of Lua itself.
    const ROOTS: [&str; 2] = [
        ".cache/corpus-snapshots/cb5d9cc42e6a237a3cb149e2e7fb5dcc71de7227697ec18328ef03cc2a82999f/source/source",
        ".cache/corpus-snapshots/5f8e95583d155f36dc440ed88adc6aa6deefd0964a71302300ab265333ebdc12/source/source",
    ];

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "lua") {
                files.push(path);
            }
        }
    }

    /// Every UTF-8 file is read, with the facts of the engine wherever the grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshots; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        for root in ROOTS {
            collect(Path::new(root), &mut files);
        }
        if files.is_empty() {
            return Err("no Lua corpus files".to_owned());
        }
        files.sort();
        let (mut identical, mut foreign) = (0, 0);
        for path in &files {
            let name = path.to_string_lossy();
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if std::str::from_utf8(&source).is_err() {
                foreign += 1;
            } else if check(&name, &source)? {
                identical += 1;
            } else {
                return Err(format!("given up: {name}"));
            }
        }
        eprintln!("corpus identical={identical} not UTF-8={foreign}");
        Ok(())
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        probe("lua", check);
        probe("luau", check);
    }
}
