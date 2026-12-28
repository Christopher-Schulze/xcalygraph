//! Pascal reader for Delphi and Free Pascal: recursive descent over the tokens of `pascal_tokens`
//! into the tree of `tree`, with the facts of the tree-sitter engine (`queries/pascal.scm` and
//! the reads of `tree_reads`), or `None` for the engine.
//!
//! Both branches of `{$ifdef}` are read as they stand, like the engine does. Where they do not fit
//! together, the reader tries the first branch alone, then none of them.

use super::lexer::{Tok, Token};
use super::pascal_tokens;
use super::tree::{self, Builder, Extra, Mark, Places, RawDef, RawRef, RawTyped, Tokens, Tree};
use crate::domain::facts::{Import, NO_ARITY, RefKind, SymKind};
use crate::domain::hash::FastMap;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Hooks, Parsed};

type Bail<T> = Result<T, ()>;

/// Extracts Pascal facts without tree-sitter, or returns `None` for the engine path.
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
    let tokens = pascal_tokens::tokens(source);
    if let Some(bad) = tokens.toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let whole = read(text, &lower, &tokens);
    let fitting;
    let tree = match whole.tree {
        Some(tree) => tree,
        None => {
            fitting = fitting_tokens(text, &lower, &tokens, whole.stop)?;
            read(text, &lower, &fitting).tree?
        }
    };
    let mut parsed = tree::assemble(&tree, path, hooks, places(&tree, path));
    read_constants(&tree, &mut parsed);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, tokens.comments(), &mut parsed.facts);
    }
    Some(parsed)
}

/// The tree of a file, or where the reader gave it up.
struct Attempt<'a> {
    tree: Option<Tree<'a>>,
    stop: u32,
}

fn read<'a>(text: &'a str, lower: &'a str, tokens: &'a Tokens) -> Attempt<'a> {
    let mut skim = Skim {
        lower,
        toks: &tokens.toks,
        extras: &tokens.extras,
        pos: 0,
        build: Builder::new(text, tokens),
        negated: false,
        depth: 0,
    };
    if skim.file().is_err() {
        let stop = skim.tok(skim.pos).map_or(u32::MAX, |token| token.start);
        super::given_up(stop);
        return Attempt { tree: None, stop };
    }
    Attempt {
        tree: Some(skim.build.finish("root")),
        stop: u32::MAX,
    }
}

/// The tokens without the branches that do not fit together.
fn fitting_tokens(text: &str, lower: &str, tokens: &Tokens, stop: u32) -> Option<Tokens> {
    let known = pascal_tokens::conditions(text, tokens);
    tree::fit(tokens, &known, stop, |fewer| {
        let attempt = read(text, lower, fewer);
        attempt.tree.is_none().then_some(attempt.stop)
    })
}

struct Skim<'a> {
    /// The text in small letters, at the same places.
    lower: &'a str,
    toks: &'a [Token],
    extras: &'a [Extra],
    pos: usize,
    build: Builder<'a>,
    /// `not`, `@` or a sign stands in front of the operand, whose chain the grammar cuts at `^`.
    negated: bool,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

/// Words that name nothing without a `&`.
fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "array"
            | "as"
            | "asm"
            | "begin"
            | "case"
            | "class"
            | "const"
            | "constructor"
            | "destructor"
            | "dispinterface"
            | "div"
            | "do"
            | "downto"
            | "else"
            | "end"
            | "except"
            | "exports"
            | "file"
            | "finalization"
            | "finally"
            | "for"
            | "function"
            | "goto"
            | "if"
            | "implementation"
            | "in"
            | "inherited"
            | "initialization"
            | "interface"
            | "is"
            | "label"
            | "library"
            | "mod"
            | "nil"
            | "not"
            | "of"
            | "or"
            | "packed"
            | "procedure"
            | "program"
            | "property"
            | "raise"
            | "record"
            | "repeat"
            | "resourcestring"
            | "set"
            | "shl"
            | "shr"
            | "then"
            | "threadvar"
            | "to"
            | "try"
            | "type"
            | "unit"
            | "until"
            | "uses"
            | "var"
            | "while"
            | "with"
            | "xor"
    )
}

fn is_routine(word: &str) -> bool {
    matches!(
        word,
        "procedure" | "function" | "constructor" | "destructor" | "operator"
    )
}

fn is_visibility(word: &str) -> bool {
    matches!(
        word,
        "private" | "protected" | "public" | "published" | "automated"
    )
}

/// Words behind the head of a routine, and whether the grammar knows them.
fn directive(word: &str) -> Option<bool> {
    Some(match word {
        "static" | "virtual" | "dynamic" | "abstract" | "override" | "overload" | "reintroduce"
        | "inline" | "stdcall" | "cdecl" | "pascal" | "register" | "assembler" | "noreturn"
        | "local" | "far" | "near" | "default" | "nodefault" | "deprecated" | "experimental"
        | "message" | "platform" | "unimplemented" | "cppdecl" | "cvar" | "mwpascal"
        | "nostackframe" | "interrupt" | "iocheck" | "hardfloat" | "softfloat"
        | "ms_abi_default" | "ms_abi_cdecl" | "saveregisters" | "sysv_abi_default"
        | "sysv_abi_cdecl" | "vectorcall" | "varargs" | "winapi" | "public" | "export"
        | "alias" | "dispid" => true,
        "safecall" | "final" | "sealed" | "unsafe" | "library" | "delayed" | "syscall"
        | "compilerproc" | "weakexternal" | "internproc" | "internconst" | "rtlproc"
        | "enumerator" | "discardresult" | "oldfpccall" | "section" => false,
        _ => return None,
    })
}

fn is_convention(word: &str) -> bool {
    matches!(
        word,
        "stdcall" | "cdecl" | "pascal" | "register" | "safecall" | "winapi" | "varargs"
    )
}

/// How tight an operator between two operands binds.
fn precedence(sign: &str) -> Option<u8> {
    Some(match sign {
        "=" | "<>" | "<" | ">" | "<=" | ">=" | "in" | "is" => 1,
        "+" | "-" | "or" | "xor" => 2,
        "*" | "/" | "div" | "mod" | "and" | "shl" | "shr" | "as" | "**" => 3,
        _ => return None,
    })
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.toks.get(index)
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    /// The token in small letters.
    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index)
            .and_then(|token| self.lower.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn word_at(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Tok::Word) {
            self.text_of(index)
        } else {
            ""
        }
    }

    fn sign_at(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Tok::Punct) {
            self.text_of(index)
        } else {
            ""
        }
    }

    fn at(&self, sign: &str) -> bool {
        self.sign_at(self.pos) == sign
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_at(self.pos) == word
    }

    /// Takes the next token without a node.
    fn pass(&mut self) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        self.build.pass(token);
        self.pos += 1;
        Ok(())
    }

    fn leaf(&mut self, kind: &'static str, field: &'static str) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        self.build.leaf(token, kind, true);
        self.build.field(field);
        self.pos += 1;
        Ok(())
    }

    /// Takes a keyword or an operator, which the grammar gives a node of its own.
    fn key(&mut self) -> Bail<()> {
        self.leaf("k", "")
    }

    fn eat(&mut self, sign: &str) -> bool {
        self.at(sign) && self.pass().is_ok()
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.at_word(word) && self.key().is_ok()
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    /// Takes a sign that the grammar gives a node of its own.
    fn expect_key(&mut self, sign: &str) -> Bail<()> {
        self.at(sign).then_some(()).ok_or(())?;
        self.key()
    }

    /// The sign between the parts of a list; none in front of the bracket that closes it.
    fn separator(&mut self, sign: &str, close: &str) -> Bail<()> {
        if self.at(close) {
            return Ok(());
        }
        self.expect(sign)?;
        // `[A, {$I %FPCVERSION%}]` ends with a value of its own.
        if self.at(close) && self.is_included() {
            super::beyond_grammar();
            return Ok(());
        }
        (!self.at(close)).then_some(()).ok_or(())
    }

    fn mark(&mut self) -> Bail<Mark> {
        let token = self.tok(self.pos).ok_or(())?;
        Ok(self.build.mark(token))
    }

    fn is_name(&self, index: usize) -> bool {
        self.kind(index) == Some(Tok::Word) && !is_reserved(self.text_of(index))
    }

    fn name(&mut self, field: &'static str) -> Bail<()> {
        self.is_name(self.pos).then_some(()).ok_or(())?;
        self.leaf("identifier", field)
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

    /// Notes that the grammar makes something else of the next token.
    /// `cdecl` and the like behind the type of a routine, also behind its semicolon. Several stand
    /// there when each branch of a condition has one.
    fn conventions(&mut self) -> Bail<()> {
        let first = self.pos + usize::from(self.at(";"));
        let mut behind = first;
        while is_convention(self.word_at(behind)) {
            behind += 1;
        }
        if behind > first && matches!(self.sign_at(behind), ";" | "=") {
            super::beyond_grammar();
            while self.pos < behind {
                self.pass()?;
            }
        }
        Ok(())
    }

    fn cut_differently(&self) {
        if let Some(token) = self.tok(self.pos) {
            super::beyond_grammar_at(token.start as usize);
        }
    }

    /// `{$I version.inc}` stands in front of the next token.
    fn is_included(&self) -> bool {
        let written = self.directive_in_front();
        written.starts_with("{$i ") || written.starts_with("{$include ")
    }

    /// The directive that stands last in front of the next token, in small letters.
    fn directive_in_front(&self) -> &'a str {
        let last = self.pos.checked_sub(1).and_then(|last| self.tok(last));
        let from = last.map_or(0, |last| last.end);
        let to = self.tok(self.pos).map_or(u32::MAX, |token| token.start);
        let count = self.extras.partition_point(|extra| extra.start < to);
        self.extras[..count]
            .iter()
            .rev()
            .take_while(|extra| extra.start >= from)
            .find(|extra| extra.kind == "pp")
            .and_then(|extra| self.lower.get(extra.start as usize..extra.end as usize))
            .unwrap_or_default()
    }
}

// ---- units ----

impl<'a> Skim<'a> {
    fn file(&mut self) -> Bail<()> {
        if self.toks.is_empty() {
            return Ok(());
        }
        let next = self.sign_at(self.pos + 1);
        match self.word_at(self.pos) {
            "unit" if next.is_empty() => self.unit()?,
            "program" | "library" if next.is_empty() => self.program()?,
            "package" if next.is_empty() => self.package()?,
            _ => {
                let mark = self.mark()?;
                self.definitions(true)?;
                if self.at_word("begin") {
                    self.block(false)?;
                }
                // A program needs no head.
                if self.at(".") {
                    super::beyond_grammar();
                    self.key()?;
                    self.build.close(mark, "program");
                    self.pos = self.toks.len();
                }
            }
        }
        (self.pos == self.toks.len()).then_some(()).ok_or(())
    }

    /// The point behind the last `end`; what follows it is no source any more.
    fn end_of_file(&mut self) -> Bail<()> {
        self.expect_key(".")
    }

    fn rest_is_ignored(&mut self) {
        if self.pos < self.toks.len() {
            super::beyond_grammar();
            self.pos = self.toks.len();
        }
    }

    /// `Horse.Core`
    fn module_name(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("")?;
        while self.at(".") {
            self.key()?;
            // `System.Classes.Library`
            self.member_name("")?;
        }
        self.build.close(mark, "moduleName");
        Ok(())
    }

    /// `platform`, `deprecated 'text'` behind the name of a unit or a declaration.
    fn hints(&mut self) -> Bail<()> {
        while matches!(
            self.word_at(self.pos),
            "platform" | "deprecated" | "library" | "experimental" | "unimplemented"
        ) {
            super::beyond_grammar();
            self.pass()?;
            if self.kind(self.pos) == Some(Tok::Str) {
                self.pass()?;
            }
        }
        Ok(())
    }

    fn program(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let kind = if self.at_word("library") {
            "library"
        } else {
            "program"
        };
        self.key()?;
        self.module_name()?;
        if self.eat("(") {
            super::beyond_grammar();
            loop {
                self.pass()?;
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        self.hints()?;
        self.expect(";")?;
        self.definitions(true)?;
        if kind == "library" && self.at_word("end") {
            self.key()?;
        } else {
            self.block(false)?;
        }
        self.end_of_file()?;
        self.build.close(mark, kind);
        self.rest_is_ignored();
        Ok(())
    }

    /// `package A; requires rtl; contains B in 'B.pas'; end.` of Delphi.
    fn package(&mut self) -> Bail<()> {
        super::beyond_grammar();
        let mark = self.mark()?;
        self.key()?;
        self.module_name()?;
        self.expect(";")?;
        while matches!(self.word_at(self.pos), "requires" | "contains") {
            self.uses()?;
        }
        self.expect_word("end")?;
        self.end_of_file()?;
        self.build.close(mark, "unit");
        self.rest_is_ignored();
        Ok(())
    }

    fn unit(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        self.module_name()?;
        self.hints()?;
        self.expect(";")?;
        loop {
            let section = self.mark()?;
            let kind = match self.word_at(self.pos) {
                "interface" => {
                    self.key()?;
                    self.definitions(false)?;
                    "interface"
                }
                "implementation" => {
                    self.key()?;
                    self.definitions(true)?;
                    "implementation"
                }
                "initialization" => {
                    self.key()?;
                    self.statements()?;
                    "initialization"
                }
                "finalization" => {
                    self.key()?;
                    self.statements()?;
                    "finalization"
                }
                // `begin` is an older word for `initialization`.
                "begin" => {
                    super::beyond_grammar();
                    self.key()?;
                    self.statements()?;
                    "initialization"
                }
                "end" => break,
                _ => return Err(()),
            };
            self.build.close(section, kind);
        }
        self.key()?;
        self.end_of_file()?;
        self.build.close(mark, "unit");
        self.rest_is_ignored();
        Ok(())
    }

    /// `uses A, B.C in 'C.pas';`
    fn uses(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        while !self.at(";") {
            self.module_name()?;
            if self.at_word("in") {
                super::beyond_grammar();
                self.pass()?;
                (self.kind(self.pos) == Some(Tok::Str))
                    .then_some(())
                    .ok_or(())?;
                self.pass()?;
            }
            if !self.at(";") {
                self.expect(",")?;
                self.is_name(self.pos).then_some(()).ok_or(())?;
            }
        }
        self.pass()?;
        self.build.close(mark, "declUses");
        Ok(())
    }
}

// ---- declarations ----

impl<'a> Skim<'a> {
    /// The declarations up to a word that starts none; `bodies` tells whether routines have one.
    fn definitions(&mut self, bodies: bool) -> Bail<()> {
        loop {
            match self.word_at(self.pos) {
                "uses" => self.uses()?,
                "type" => self.types()?,
                "var" | "threadvar" => self.variables()?,
                "const" | "resourcestring" => self.constants()?,
                "label" => self.labels()?,
                "exports" => self.exports()?,
                "property" => {
                    // Only Free Pascal has properties outside of a class.
                    self.property()?;
                    if bodies {
                        super::beyond_grammar();
                    }
                }
                "class" if is_routine(self.word_at(self.pos + 1)) => self.routine(bodies)?,
                word if is_routine(word) && word != "operator" => self.routine(bodies)?,
                "operator" if self.sign_at(self.pos + 1) != ":" => self.routine(bodies)?,
                "generic" if is_routine(self.word_at(self.pos + 1)) => self.routine(bodies)?,
                _ if self.at("[") => self.attributed(bodies)?,
                _ => return Ok(()),
            }
        }
    }

    /// `[Test] procedure Run;`: the attributes belong to what follows.
    fn attributed(&mut self, bodies: bool) -> Bail<()> {
        let mut at = self.pos;
        while self.sign_at(at) == "[" {
            at = self.behind_bracket(at);
        }
        let word = self.word_at(at);
        (is_routine(word) || word == "class")
            .then_some(())
            .ok_or(())?;
        self.routine(bodies)
    }

    /// The place behind the bracket that opens here.
    fn behind_bracket(&self, from: usize) -> usize {
        let mut depth = 0_usize;
        let mut at = from;
        while let Some(token) = self.tok(at) {
            at += 1;
            if token.kind == Tok::Punct {
                match self.text_of(at - 1) {
                    "(" | "[" => depth += 1,
                    ")" | "]" => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if depth == 0 {
                break;
            }
        }
        at
    }

    /// `[Route('/a'), Test]`, `[assembly: ComVisible(False)]`
    fn attributes(&mut self) -> Bail<()> {
        if !self.at("[") {
            return Ok(());
        }
        let mark = self.mark()?;
        while self.eat("[") {
            if self.is_name(self.pos) && self.sign_at(self.pos + 1) == ":" {
                self.name("")?;
                self.pass()?;
            }
            while !self.eat("]") {
                self.reference()?;
                self.separator(",", "]")?;
            }
        }
        self.build.close(mark, "rttiAttributes");
        Ok(())
    }

    /// `A, B, C`
    fn names(&mut self) -> Bail<()> {
        self.name("name")?;
        while self.eat(",") {
            self.name("name")?;
        }
        Ok(())
    }

    /// The attributes in front of a member do not hide what it is.
    fn declares(&self, sign: &str) -> bool {
        let mut at = self.pos;
        while self.sign_at(at) == "[" {
            at = self.behind_bracket(at);
        }
        // `operator =(A, B: TRow): Boolean;`
        if self.word_at(at) == "operator" && self.sign_at(at + 2) == "(" {
            return false;
        }
        if sign == "=" {
            at += usize::from(self.word_at(at) == "generic" && self.is_name(at + 1));
            if self.is_name(at) && self.sign_at(at + 1) == "<" {
                return true;
            }
        }
        while self.is_name(at) && self.sign_at(at + 1) == "," {
            at += 2;
        }
        self.is_name(at) && self.sign_at(at + 1) == sign
    }

    fn types(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        while self.declares("=") {
            self.type_declaration()?;
        }
        self.build.close(mark, "declTypes");
        Ok(())
    }

    fn type_declaration(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.attributes()?;
        if self.at_word("generic") && self.is_name(self.pos + 1) {
            self.key()?;
        }
        self.generic_name()?;
        self.build.field("name");
        self.expect_key("=")?;
        let word = self.word_at(self.pos);
        let next = self.word_at(self.pos + 1);
        let packed = usize::from(matches!(word, "packed" | "bitpacked"));
        let inner = self.word_at(self.pos + packed);
        if matches!(word, "class" | "record" | "type") && next == "helper" {
            self.helper()?;
        } else if word == "class" && next == "of" {
            self.a_type("")?;
        } else if matches!(
            inner,
            "class" | "record" | "object" | "objcclass" | "objccategory" | "objcprotocol"
        ) {
            self.class()?;
        } else if matches!(inner, "interface" | "dispinterface") {
            self.interface()?;
        } else {
            // `type string` makes a type of its own.
            if word == "type" {
                super::beyond_grammar();
                self.pass()?;
            }
            self.a_type("")?;
        }
        self.build.field("type");
        self.hints()?;
        self.expect(";")?;
        self.directives()?;
        self.build.close(mark, "declType");
        Ok(())
    }

    /// `(TBase, IRow)` behind the word of a class.
    fn parents(&mut self) -> Bail<()> {
        if !self.eat("(") {
            return Ok(());
        }
        while !self.eat(")") {
            self.type_reference("parent")?;
            self.separator(",", ")")?;
        }
        Ok(())
    }

    fn class(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if matches!(self.word_at(self.pos), "packed" | "bitpacked") {
            if self.at_word("bitpacked") {
                super::beyond_grammar();
            }
            self.key()?;
        }
        self.key()?;
        loop {
            match self.word_at(self.pos) {
                "abstract" if self.sign_at(self.pos + 1) != ":" => self.key()?,
                "sealed" if self.sign_at(self.pos + 1) != ":" => {
                    super::beyond_grammar();
                    self.pass()?;
                }
                "external" if self.sign_at(self.pos + 1) != ":" => {
                    self.key()?;
                    if self.kind(self.pos) == Some(Tok::Str) {
                        super::beyond_grammar();
                        self.pass()?;
                    }
                    if self.at_word("name") {
                        self.key()?;
                        self.operand()?;
                    }
                }
                _ => break,
            }
        }
        self.parents()?;
        // `TRow = class;` announces a class, `TRow = class(TBase);` has no members.
        if !self.at(";") {
            self.members()?;
        }
        self.build.close(mark, "declClass");
        Ok(())
    }

    fn interface(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        self.parents()?;
        if !self.at(";") {
            if self.at("[") && self.sign_at(self.pos + 2) == "]" {
                let guid = self.mark()?;
                self.pass()?;
                self.reference()?;
                self.expect("]")?;
                self.build.close(guid, "guid");
                self.build.field("guid");
            }
            self.members()?;
        }
        self.build.close(mark, "declIntf");
        Ok(())
    }

    /// `class helper (TBase) for TRow .. end`
    fn helper(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        self.key()?;
        self.parents()?;
        self.expect_word("for")?;
        self.type_reference("")?;
        self.members()?;
        self.build.close(mark, "declHelper");
        Ok(())
    }

    /// A word that opens a section of a class; a field may have its name.
    fn at_section(&self) -> bool {
        let strict = self.at_word("strict") && is_visibility(self.word_at(self.pos + 1));
        let opens = is_visibility(self.word_at(self.pos))
            || matches!(self.word_at(self.pos), "required" | "optional");
        strict || opens && !matches!(self.sign_at(self.pos + 1), ":" | "," | "=")
    }

    /// Everything up to the `end` of a class or record.
    fn members(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.section()?;
            while skim.at_section() {
                let mark = skim.mark()?;
                skim.eat_word("strict");
                if skim.at_word("automated") {
                    super::beyond_grammar();
                }
                skim.key()?;
                skim.section()?;
                skim.build.close(mark, "declSection");
            }
            if skim.at_word("case") {
                skim.variants()?;
            }
            skim.expect_word("end")
        })
    }

    /// The members up to the next section.
    fn section(&mut self) -> Bail<()> {
        let mut behind = false;
        loop {
            let word = self.word_at(self.pos);
            let next = self.word_at(self.pos + 1);
            if self.at_section() || matches!(word, "end" | "case") {
                return Ok(());
            }
            if self.declares(":") {
                // The grammar wants the fields in front of the other members.
                if behind {
                    super::beyond_grammar();
                }
                self.field()?;
                continue;
            }
            behind = true;
            match word {
                "type" => self.types()?,
                "const" | "resourcestring" => self.constants()?,
                "var" | "threadvar" => self.variables()?,
                "property" => self.property()?,
                "class" if next == "property" => self.property()?,
                "class" if matches!(next, "var" | "threadvar") => self.variables()?,
                "class" if next == "const" => self.constants()?,
                "class" if is_routine(next) => self.head()?,
                "generic" if is_routine(next) => self.head()?,
                word if is_routine(word) => self.head()?,
                _ if self.at("[") => {
                    let mut at = self.pos;
                    while self.sign_at(at) == "[" {
                        at = self.behind_bracket(at);
                    }
                    at += usize::from(self.word_at(at) == "class");
                    if self.word_at(at) == "property" {
                        self.property()?;
                    } else {
                        is_routine(self.word_at(at)).then_some(()).ok_or(())?;
                        self.head()?;
                    }
                }
                _ => return Err(()),
            }
        }
    }

    /// `A, B: Integer;`; the last one needs no semicolon.
    fn field(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.attributes()?;
        self.names()?;
        self.expect(":")?;
        self.a_type("type")?;
        self.conventions()?;
        if self.at("=") {
            self.default_value("defaultValue")?;
        }
        self.hints()?;
        if self.at_word("end") {
            super::beyond_grammar();
        } else {
            self.expect(";")?;
        }
        self.build.close(mark, "declField");
        Ok(())
    }

    /// `case Kind: Integer of 0: (A: Byte); 1: (B, C: Word);`
    fn variants(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        if self.is_name(self.pos) && self.sign_at(self.pos + 1) == ":" {
            self.name("name")?;
            self.pass()?;
        }
        self.type_reference("type")?;
        self.expect_word("of")?;
        while !self.at_word("end") && !self.at(")") {
            let clause = self.mark()?;
            self.case_label()?;
            self.expect("(")?;
            while !self.at(")") {
                if self.at_word("case") {
                    self.deeper(Self::variants)?;
                    break;
                }
                let field = self.mark()?;
                self.names()?;
                self.expect(":")?;
                self.a_type("type")?;
                self.build.close(field, "declField");
                if !self.at(")") {
                    self.expect(";")?;
                }
            }
            self.eat(";");
            self.expect(")")?;
            self.build.close(clause, "declVariantClause");
            if !self.eat(";") {
                break;
            }
        }
        self.build.close(mark, "declVariant");
        Ok(())
    }

    fn variables(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.eat_word("class");
        self.key()?;
        while !self.at_section() && self.declares(":") {
            self.variable()?;
        }
        self.build.close(mark, "declVars");
        Ok(())
    }

    fn variable(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.attributes()?;
        self.names()?;
        self.expect(":")?;
        self.a_type("type")?;
        self.conventions()?;
        self.hints()?;
        if self.at_word("absolute") {
            self.key()?;
            self.expression()?;
        } else if self.at("=") {
            self.default_value("defaultValue")?;
        }
        self.hints()?;
        self.expect(";")?;
        self.directives()?;
        self.build.close(mark, "declVar");
        Ok(())
    }

    fn constants(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.eat_word("class");
        self.key()?;
        while !self.at_section() && (self.declares("=") || self.declares(":")) {
            let constant = self.mark()?;
            self.attributes()?;
            self.name("name")?;
            if self.eat(":") {
                self.a_type("type")?;
            }
            self.default_value("defaultValue")?;
            self.hints()?;
            self.expect(";")?;
            self.directives()?;
            self.build.close(constant, "declConst");
        }
        self.build.close(mark, "declConsts");
        Ok(())
    }

    fn labels(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        loop {
            let label = self.mark()?;
            if self.kind(self.pos) == Some(Tok::Number) {
                super::beyond_grammar();
                self.pass()?;
            } else {
                self.name("name")?;
            }
            self.build.close(label, "declLabel");
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        self.build.close(mark, "declLabels");
        Ok(())
    }

    /// `exports Run name 'run', Stop index 2;`
    fn exports(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        while !self.at(";") {
            let export = self.mark()?;
            self.generic_name()?;
            loop {
                match self.word_at(self.pos) {
                    "name" | "index" => {
                        self.key()?;
                        self.expression()?;
                    }
                    "resident" => {
                        super::beyond_grammar();
                        self.pass()?;
                    }
                    _ => break,
                }
            }
            self.build.close(export, "declExport");
            if !self.at(";") {
                self.expect(",")?;
            }
        }
        self.pass()?;
        self.build.close(mark, "declExports");
        Ok(())
    }

    /// `= 1`, `= (X: 1; Y: 2)`, `= ((1, 2), (3, 4))`
    fn default_value(&mut self, field: &'static str) -> Bail<()> {
        let mark = self.mark()?;
        self.expect_key("=")?;
        self.initializer()?;
        self.build.close(mark, "defaultValue");
        self.build.field(field);
        Ok(())
    }

    fn initializer(&mut self) -> Bail<()> {
        self.deeper(Self::written_initializer)
    }

    fn written_initializer(&mut self) -> Bail<()> {
        if !self.at("(") {
            return self.expression();
        }
        let behind = self.behind_bracket(self.pos);
        let whole = matches!(self.sign_at(behind), ";" | "," | ")")
            || matches!(
                self.word_at(behind),
                "platform" | "deprecated" | "library" | "end"
            );
        let mark = self.mark()?;
        if self.is_name(self.pos + 1) && self.sign_at(self.pos + 2) == ":" {
            self.pass()?;
            while !self.at(")") {
                let field = self.mark()?;
                self.name("name")?;
                self.expect(":")?;
                self.initializer()?;
                self.build.field("value");
                self.build.close(field, "recInitializerField");
                if !self.at(")") {
                    self.expect(";")?;
                    // The grammar knows no semicolon behind the last field.
                    if self.at(")") {
                        super::beyond_grammar();
                    }
                }
            }
            self.pass()?;
            self.build.close(mark, "recInitializer");
            return Ok(());
        }
        // `(1)` alone is a value in brackets, `()` an empty list.
        if self.sign_at(self.pos + 1) == ")" {
            super::beyond_grammar();
        } else if !whole || !self.lists(behind) {
            return self.expression();
        }
        self.pass()?;
        while !self.at(")") {
            self.initializer()?;
            self.separator(",", ")")?;
        }
        self.pass()?;
        self.build.close(mark, "arrInitializer");
        Ok(())
    }

    /// The bracket that opens here holds several values or another list.
    fn lists(&self, behind: usize) -> bool {
        let mut depth = 0_usize;
        for at in self.pos..behind {
            match self.sign_at(at) {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                "," if depth == 1 => return true,
                ":" if depth == 2 && self.is_name(at.saturating_sub(1)) => return true,
                _ => {}
            }
        }
        false
    }

    /// `property Items[Index: Integer]: TRow read GetItem write SetItem; default;`
    fn property(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.attributes()?;
        self.eat_word("class");
        self.expect_word("property")?;
        self.name("name")?;
        if self.at("[") {
            let list = self.mark()?;
            self.pass()?;
            while !self.at("]") {
                self.argument()?;
                self.separator(";", "]")?;
            }
            self.pass()?;
            self.build.close(list, "declPropArgs");
            self.build.field("args");
        }
        if self.eat(":") {
            self.a_type("type")?;
        } else {
            // The property of the parent under another visibility.
            super::beyond_grammar();
        }
        while !self.at(";") {
            let word = self.word_at(self.pos);
            match word {
                "read" | "write" | "add" | "remove" => {
                    let field = if word == "read" { "getter" } else { "setter" };
                    self.key()?;
                    if self.is_name(self.pos) && !matches!(self.sign_at(self.pos + 1), "." | "[") {
                        self.name(field)?;
                    } else {
                        super::beyond_grammar();
                        self.reference()?;
                    }
                }
                "index" | "dispid" | "default" | "stored" => {
                    self.key()?;
                    self.expression()?;
                }
                "implements" => {
                    self.key()?;
                    self.expression()?;
                    while self.eat(",") {
                        self.expression()?;
                    }
                }
                "nodefault" => self.key()?,
                "readonly" | "writeonly" => {
                    super::beyond_grammar();
                    self.pass()?;
                }
                _ => {
                    self.hints()?;
                    self.at(";").then_some(()).ok_or(())?;
                }
            }
        }
        self.pass()?;
        // `default;` makes it the property that brackets behind an object read.
        if matches!(
            self.word_at(self.pos),
            "default" | "deprecated" | "platform" | "experimental" | "enumerator"
        ) && !matches!(self.sign_at(self.pos + 1), ":" | "," | "=")
        {
            self.directives()?;
        }
        self.build.close(mark, "declProp");
        Ok(())
    }
}

// ---- routines ----

impl<'a> Skim<'a> {
    /// `TList<T>.TRow.Load`
    fn generic_name(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.generic_part(mark)?;
        while self.at(".") {
            self.build.field("lhs");
            self.key()?;
            let part = self.mark()?;
            self.generic_part(part)?;
            self.build.field("rhs");
            self.build.close(mark, "genericDot");
        }
        Ok(())
    }

    fn generic_part(&mut self, mark: Mark) -> Bail<()> {
        self.name("")?;
        if !self.at("<") {
            return Ok(());
        }
        self.build.field("entity");
        self.key()?;
        let list = self.mark()?;
        while !self.at(">") {
            let argument = self.mark()?;
            self.names()?;
            if self.eat(":") {
                loop {
                    if matches!(
                        self.word_at(self.pos),
                        "class" | "record" | "constructor" | "interface" | "unmanaged"
                    ) {
                        // The grammar takes the word for the name of a type.
                        let word = self.mark()?;
                        self.cut_differently();
                        self.key()?;
                        self.build.close(word, "typeref");
                        self.build.field("type");
                    } else {
                        self.type_reference("type")?;
                    }
                    if !self.eat(",") {
                        break;
                    }
                    super::beyond_grammar();
                }
            }
            self.build.close(argument, "genericArg");
            self.separator(";", ">")?;
        }
        self.build.close(list, "genericArgs");
        self.build.field("args");
        self.key()?;
        self.build.close(mark, "genericTpl");
        Ok(())
    }

    /// `class function TRow.Load(const Id: Integer): Boolean; static; overload;`
    fn head(&mut self) -> Bail<()> {
        self.routine_head().map(|_| ())
    }

    /// The head of a routine; true when its body is elsewhere.
    fn routine_head(&mut self) -> Bail<bool> {
        let mark = self.mark()?;
        self.attributes()?;
        if self.at_word("generic") {
            self.key()?;
        }
        self.eat_word("class");
        let operator = self.at_word("operator");
        self.key()?;
        if operator && !self.is_name(self.pos) {
            // `operator + (A, B: TRow) Sum: TRow`
            let name = self.mark()?;
            (precedence(self.text_of(self.pos)).is_some()
                || matches!(self.text_of(self.pos), "not" | ":=" | "><"))
            .then_some(())
            .ok_or(())?;
            self.key()?;
            self.build.close(name, "operatorName");
        } else if operator && self.sign_at(self.pos + 1) == "." && !self.is_name(self.pos + 2) {
            // `class operator TRow.=(A, B: TRow): Boolean`
            super::beyond_grammar();
            let name = self.mark()?;
            self.name("")?;
            self.pass()?;
            self.key()?;
            self.build.close(name, "operatorName");
        } else {
            self.generic_name()?;
        }
        self.build.field("name");
        if self.at("(") {
            self.arguments_of_head()?;
        }
        if operator && self.is_name(self.pos) {
            self.name("resultName")?;
        }
        if self.eat(":") {
            if operator {
                self.a_type("type")?;
            } else {
                self.type_reference("type")?;
            }
        } else if operator {
            return Err(());
        }
        if self.at("=") {
            self.default_value("assign")?;
        }
        self.hints()?;
        // Free Pascal takes the words behind a head without a semicolon, too.
        if !self.at(";") && directive(self.word_at(self.pos)).is_some() {
            super::beyond_grammar();
        } else {
            self.expect(";")?;
        }
        let elsewhere = self.directives()?;
        self.build.close(mark, "declProc");
        Ok(elsewhere)
    }

    fn arguments_of_head(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expect("(")?;
        while !self.at(")") {
            self.argument()?;
            self.separator(";", ")")?;
        }
        self.pass()?;
        self.build.close(mark, "declArgs");
        self.build.field("args");
        Ok(())
    }

    /// `const A, B: Integer = 1`, `var Buffer`
    fn argument(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.at("[") {
            super::beyond_grammar();
            self.attributes()?;
        }
        let word = self.word_at(self.pos);
        let marked = matches!(word, "out" | "constref");
        let passed = matches!(word, "var" | "const") || marked && self.is_name(self.pos + 1);
        // An argument may have the name of these words.
        if marked && !passed {
            super::beyond_grammar();
        }
        if passed {
            self.key()?;
            if self.at("[") {
                super::beyond_grammar();
                self.attributes()?;
            }
        }
        self.names()?;
        if self.eat(":") {
            self.a_type("type")?;
            if self.at("=") {
                self.default_value("defaultValue")?;
            }
        } else {
            passed.then_some(()).ok_or(())?;
        }
        self.build.close(mark, "declArg");
        Ok(())
    }

    /// `virtual; abstract; external 'lib' name 'run';`: true when the body is elsewhere.
    fn directives(&mut self) -> Bail<bool> {
        let mut elsewhere = false;
        loop {
            let behind = self.behind_bracket(self.pos);
            if self.at("[") && self.sign_at(behind) == ";" {
                // `[public, alias: 'run'];` of Free Pascal
                super::beyond_grammar();
                while self.pos <= behind {
                    self.pass()?;
                }
                continue;
            }
            let word = self.word_at(self.pos);
            if matches!(
                self.sign_at(self.pos + 1),
                ":" | "," | "=" | "." | ":=" | "("
            ) && word != "alias"
            {
                return Ok(elsewhere);
            }
            if word == "forward" {
                self.key()?;
                elsewhere = true;
            } else if word == "external" {
                self.external()?;
                elsewhere = true;
                continue;
            } else {
                let Some(known) = directive(word) else {
                    return Ok(elsewhere);
                };
                if word == "library" && self.sign_at(self.pos + 1) != ";" {
                    return Ok(elsewhere);
                }
                // `public` opens a section, `public;` and `public name 'run';` end a head.
                if word == "public"
                    && self.sign_at(self.pos + 1) != ";"
                    && (self.word_at(self.pos + 1) != "name"
                        || matches!(self.sign_at(self.pos + 2), ":" | ","))
                {
                    return Ok(elsewhere);
                }
                if !known {
                    super::beyond_grammar();
                }
                let mark = self.mark()?;
                self.key()?;
                if word == "alias" {
                    self.expect(":")?;
                }
                if matches!(word, "public" | "message") {
                    self.eat_word("name");
                }
                if !self.at(";") {
                    if !matches!(
                        word,
                        "message" | "deprecated" | "export" | "alias" | "public" | "dispid"
                    ) {
                        super::beyond_grammar();
                        // `stdcall overload;` in one breath.
                        if directive(self.word_at(self.pos)).is_some()
                            || matches!(self.word_at(self.pos), "external" | "forward")
                        {
                            self.build.close(mark, "procAttribute");
                            continue;
                        }
                    }
                    self.expression()?;
                }
                self.build.close(mark, "procAttribute");
                self.build.field("attribute");
            }
            if self.at(";") {
                self.pass()?;
            } else {
                return Err(());
            }
        }
    }

    /// `external 'lib.dll' name 'run' delayed;`
    fn external(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        if !self.at(";") && !matches!(self.word_at(self.pos), "name" | "index") {
            self.expression()?;
        }
        let mut parts = 0;
        while !self.at(";") {
            match self.word_at(self.pos) {
                "name" | "index" => {
                    self.key()?;
                    self.expression()?;
                    parts += 1;
                }
                "delayed" => self.key()?,
                "dependency" => {
                    super::beyond_grammar();
                    self.pass()?;
                    self.expression()?;
                    while self.eat(",") {
                        self.expression()?;
                    }
                }
                _ => return Err(()),
            }
        }
        if parts > 1 {
            super::beyond_grammar();
        }
        self.pass()?;
        self.build.close(mark, "procExternal");
        Ok(())
    }

    /// A routine outside of a class, with what it declares and its body.
    fn routine(&mut self, bodies: bool) -> Bail<()> {
        let mark = self.mark()?;
        let elsewhere = self.routine_head()?;
        if !bodies || elsewhere {
            return Ok(());
        }
        self.build.field("header");
        // `{$ifdef A} begin .. end; {$else} begin .. end; {$endif}` are bodies of one head.
        let chosen = self.directive_in_front().starts_with("{$if");
        self.body(";")?;
        if chosen {
            while self.directive_in_front().starts_with("{$else")
                && matches!(
                    self.word_at(self.pos),
                    "begin" | "asm" | "var" | "const" | "label" | "type"
                )
            {
                self.body(";")?;
            }
            if self.directive_in_front().starts_with("{$end") {
                self.build.take_extra();
            } else {
                // The grammar wants the whole bodies between the directives.
                super::beyond_grammar();
            }
        }
        self.build.close(mark, "defProc");
        Ok(())
    }

    fn body(&mut self, end: &str) -> Bail<()> {
        self.deeper(|skim| skim.definitions(true))?;
        if self.at_word("asm") {
            self.assembly(false)?;
        } else {
            self.block(false)?;
        }
        self.build.field("body");
        self.expect(end)
    }
}

// ---- types ----

impl<'a> Skim<'a> {
    /// A type as the node `type` around it.
    fn a_type(&mut self, field: &'static str) -> Bail<()> {
        self.either(Self::written_type, field)
    }

    /// `{$ifdef A} TRow {$else} TLine {$endif}` names two types; the first one fills the field.
    fn either(&mut self, read: fn(&mut Self) -> Bail<()>, field: &'static str) -> Bail<()> {
        let chosen = self.directive_in_front().starts_with("{$if");
        if chosen {
            super::beyond_grammar();
        }
        self.deeper(read)?;
        self.build.field(field);
        while chosen && self.directive_in_front().starts_with("{$else") {
            self.deeper(read)?;
        }
        Ok(())
    }

    fn written_type(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        let packed = usize::from(matches!(word, "packed" | "bitpacked"));
        if word == "bitpacked" {
            super::beyond_grammar();
        }
        match self.word_at(self.pos + packed) {
            "class" => {
                self.key()?;
                self.expect_word("of")?;
                self.type_reference("")?;
                self.build.close(mark, "declMetaClass");
            }
            "record" | "object" => {
                // A type without a name, only for one variable.
                super::beyond_grammar();
                self.class()?;
            }
            "set" => {
                if packed > 0 {
                    super::beyond_grammar();
                    self.pass()?;
                }
                self.key()?;
                self.expect_word("of")?;
                self.a_type("")?;
                self.build.close(mark, "declSet");
            }
            "array" => {
                if packed > 0 {
                    self.key()?;
                }
                self.key()?;
                if self.eat("[") {
                    while !self.at("]") {
                        self.expression_or_range()?;
                        self.separator(",", "]")?;
                    }
                    self.pass()?;
                }
                self.expect_word("of")?;
                if self.at_word("const") {
                    // The grammar takes the word for the name of a type.
                    self.cut_differently();
                    let any = self.mark()?;
                    self.key()?;
                    self.build.close(any, "typeref");
                    self.build.close(any, "type");
                } else {
                    self.a_type("")?;
                }
                self.build.close(mark, "declArray");
            }
            "file" => {
                self.key()?;
                if self.eat_word("of") {
                    self.a_type("")?;
                }
                self.build.close(mark, "declFile");
            }
            "string" if self.sign_at(self.pos + 1) != "." => {
                self.key()?;
                if self.eat("[") {
                    self.expression()?;
                    self.expect("]")?;
                }
                self.build.close(mark, "declString");
            }
            "reference" if self.word_at(self.pos + 1) == "to" => {
                self.key()?;
                self.key()?;
                matches!(self.word_at(self.pos), "procedure" | "function")
                    .then_some(())
                    .ok_or(())?;
                self.routine_type(mark)?;
            }
            "procedure" | "function" => self.routine_type(mark)?,
            _ if self.at("(") && self.names_values() => {
                self.pass()?;
                loop {
                    let value = self.mark()?;
                    self.name("name")?;
                    if self.at("=") {
                        self.default_value("value")?;
                    } else if self.eat(":=") {
                        super::beyond_grammar();
                        self.expression()?;
                    }
                    self.build.close(value, "declEnumValue");
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect(")")?;
                self.build.close(mark, "declEnum");
            }
            _ if self.spells_range() => {
                super::beyond_grammar();
                self.expression_or_range()?;
            }
            _ => {
                self.type_reference("")?;
                // `AnsiString(1251)`
                if self.eat("(") {
                    super::beyond_grammar();
                    self.expression()?;
                    self.expect(")")?;
                }
            }
        }
        self.build.close(mark, "type");
        Ok(())
    }

    /// `(Red, Green = 2)`, not `(1 + 2)..5`
    fn names_values(&self) -> bool {
        self.is_name(self.pos + 1)
            && matches!(self.sign_at(self.pos + 2), "," | ")" | "=" | ":=")
            && self.sign_at(self.behind_bracket(self.pos)) != ".."
    }

    /// `1..5`, `Low(A)..High(A)`, `-1..1`
    fn spells_range(&self) -> bool {
        let mut at = self.pos;
        loop {
            at = match self.sign_at(at) {
                ".." => return true,
                "(" | "[" => self.behind_bracket(at),
                ";" | "," | ")" | "]" | "=" | ":" | "<" | ">" => return false,
                _ => at + 1,
            };
            if self.kind(at).is_none() || matches!(self.word_at(at), "of" | "end" | "read") {
                return false;
            }
        }
    }

    /// `procedure (A: Integer) of object`, `function: Boolean; stdcall`
    fn routine_type(&mut self, mark: Mark) -> Bail<()> {
        self.key()?;
        if self.at("(") {
            self.arguments_of_head()?;
        }
        if self.eat(":") {
            self.type_reference("type")?;
        }
        if self.at_word("of") {
            self.key()?;
            self.expect_word("object")?;
        } else if self.at_word("is") && self.word_at(self.pos + 1) == "nested" {
            super::beyond_grammar();
            self.pass()?;
            self.pass()?;
        }
        while is_convention(self.word_at(self.pos)) {
            super::beyond_grammar();
            self.pass()?;
        }
        self.build.close(mark, "declProcRef");
        Ok(())
    }

    /// `TRow`, `^TRow`, `Unit.TList<TRow>` as the node `typeref`
    fn type_reference(&mut self, field: &'static str) -> Bail<()> {
        self.either(Self::written_reference, field)
    }

    fn written_reference(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.at_word("specialize") && self.is_name(self.pos + 1) {
            self.key()?;
        }
        self.type_path()?;
        self.build.close(mark, "typeref");
        Ok(())
    }

    fn type_path(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.at("^") {
            self.key()?;
            self.deeper(Self::type_path)?;
            self.build.field("operand");
            self.build.close(mark, "typerefPtr");
            return Ok(());
        }
        self.name("")?;
        loop {
            if self.at(".") {
                self.build.field("lhs");
                self.key()?;
                self.name("rhs")?;
                self.build.close(mark, "typerefDot");
            } else if self.at("<") {
                self.build.field("entity");
                self.key()?;
                let list = self.mark()?;
                loop {
                    if self.at_word("specialize") && self.is_name(self.pos + 1) {
                        super::beyond_grammar();
                        self.pass()?;
                    }
                    self.deeper(Self::type_path)?;
                    if !self.eat(",") {
                        break;
                    }
                }
                self.build.close(list, "typerefArgs");
                self.build.field("args");
                self.expect_key(">")?;
                self.build.close(mark, "typerefTpl");
            } else {
                return Ok(());
            }
        }
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    /// A word that ends a list of statements.
    fn closes(&self) -> bool {
        self.pos >= self.toks.len()
            || matches!(
                self.word_at(self.pos),
                "end" | "until" | "else" | "except" | "finally" | "finalization"
            )
    }

    fn statements(&mut self) -> Bail<()> {
        while !self.closes() {
            if self.label()? {
                // The grammar wants a statement behind a label.
                if self.closes() {
                    super::beyond_grammar();
                }
                continue;
            }
            self.statement()?;
            // Only the last one needs no semicolon.
            (self.closes() || self.ended()).then_some(()).ok_or(())?;
        }
        Ok(())
    }

    /// A semicolon stood last.
    fn ended(&self) -> bool {
        self.pos
            .checked_sub(1)
            .is_some_and(|last| self.sign_at(last) == ";")
    }

    /// Statements under a node of their own, if there are any.
    fn listed(&mut self, field: &'static str) -> Bail<()> {
        if self.closes() {
            return Ok(());
        }
        let mark = self.mark()?;
        self.statements()?;
        self.build.close(mark, "statements");
        self.build.field(field);
        Ok(())
    }

    /// `begin .. end`, with its semicolon where it is a statement.
    fn block(&mut self, ends: bool) -> Bail<()> {
        let mark = self.mark()?;
        self.expect_word("begin")?;
        self.statements()?;
        self.expect_word("end")?;
        if ends {
            self.eat(";");
        }
        self.build.close(mark, "block");
        Ok(())
    }

    /// `asm .. end`: its names may be constants of the unit.
    fn assembly(&mut self, ends: bool) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        let known = |text: &str| b".,:;+-*[]<>&%$()".contains(&text.as_bytes()[0]);
        if !self.at_word("end") {
            let body = self.mark()?;
            let label = |skim: &Self| skim.sign_at(skim.pos.saturating_sub(1)) == "@";
            while !self.at_word("end") || label(self) {
                match self.kind(self.pos).ok_or(())? {
                    Tok::Word => self.leaf("identifier", "")?,
                    Tok::Punct => {
                        // The grammar swallows the letter behind a bracket.
                        let next = self.tok(self.pos).map(|token| token.end)
                            == self.tok(self.pos + 1).map(|token| token.start);
                        let swallows = self.at("(") && next;
                        if swallows || !known(self.text_of(self.pos)) {
                            super::beyond_grammar();
                        }
                        self.pass()?;
                    }
                    _ => self.pass()?,
                }
            }
            self.build.close(body, "asmBody");
        }
        self.key()?;
        if self.at("[") {
            // `end ['eax'];` names the registers that change.
            super::beyond_grammar();
            while !self.eat("]") {
                self.pass()?;
            }
        }
        if ends {
            self.eat(";");
        }
        self.build.close(mark, "asm");
        Ok(())
    }

    /// `Again:` in front of a statement; false when there is no label.
    fn label(&mut self) -> Bail<bool> {
        let numbered = self.kind(self.pos) == Some(Tok::Number);
        if self.sign_at(self.pos + 1) != ":" || !(numbered || self.is_name(self.pos)) {
            return Ok(false);
        }
        let mark = self.mark()?;
        if numbered {
            super::beyond_grammar();
            self.pass()?;
        } else {
            self.name("")?;
        }
        self.pass()?;
        self.build.close(mark, "label");
        Ok(true)
    }

    fn statement(&mut self) -> Bail<()> {
        self.deeper(Self::bare_statement)
    }

    fn bare_statement(&mut self) -> Bail<()> {
        if self.eat(";") {
            return Ok(());
        }
        let mark = self.mark()?;
        let kind = match self.word_at(self.pos) {
            "begin" => return self.block(true),
            "asm" => return self.assembly(true),
            "if" => return self.branches(),
            "while" => {
                self.key()?;
                self.expression()?;
                self.build.field("condition");
                self.expect_word("do")?;
                self.inner()?;
                "while"
            }
            "repeat" => {
                self.key()?;
                self.listed("body")?;
                self.expect_word("until")?;
                self.expression()?;
                self.build.field("condition");
                self.eat(";");
                "repeat"
            }
            "for" => self.loop_over()?,
            "with" => {
                self.key()?;
                self.expression()?;
                self.build.field("entity");
                while self.eat(",") {
                    self.expression()?;
                    self.build.field("entity");
                }
                self.expect_word("do")?;
                self.inner()?;
                "with"
            }
            "case" => {
                self.cases()?;
                self.eat(";");
                "case"
            }
            "try" => {
                self.attempt()?;
                self.eat(";");
                "try"
            }
            "raise" => {
                self.key()?;
                if self.at(";") || self.closes() {
                    // Raises the exception again that is handled here.
                    super::beyond_grammar();
                } else {
                    self.expression()?;
                    if self.at_word("at") {
                        super::beyond_grammar();
                        self.pass()?;
                        self.expression()?;
                        while self.eat(",") {
                            self.expression()?;
                        }
                    }
                }
                self.eat(";");
                "raise"
            }
            "goto" => {
                self.key()?;
                if self.kind(self.pos) == Some(Tok::Number) {
                    super::beyond_grammar();
                    self.pass()?;
                } else {
                    self.name("")?;
                }
                self.eat(";");
                "goto"
            }
            "var" => return self.inline_variable(),
            "const" => {
                super::beyond_grammar();
                self.key()?;
                self.name("name")?;
                if self.eat(":") {
                    self.a_type("")?;
                }
                self.default_value("defaultValue")?;
                self.build.close(mark, "declConst");
                self.eat(";");
                return Ok(());
            }
            _ => {
                self.expression()?;
                if self.at_assignment() {
                    self.assigned(mark)?;
                    self.eat(";");
                    return Ok(());
                }
                self.eat(";");
                "statement"
            }
        };
        self.build.close(mark, kind);
        Ok(())
    }

    /// The statement inside of another one; it may be missing.
    fn inner(&mut self) -> Bail<()> {
        if self.closes() {
            return Ok(());
        }
        self.part("body")
    }

    /// A statement as a part of another one; `;` alone leaves no node.
    fn part(&mut self, field: &'static str) -> Bail<()> {
        let before = self.build.size();
        while self.label()? {
            super::beyond_grammar();
        }
        self.statement()?;
        if self.build.size() > before {
            self.build.field(field);
        }
        Ok(())
    }

    fn at_assignment(&self) -> bool {
        matches!(self.sign_at(self.pos), ":=" | "+=" | "-=" | "*=" | "/=")
    }

    /// `:= value` behind the left side.
    fn assigned(&mut self, mark: Mark) -> Bail<()> {
        self.build.field("lhs");
        self.key()?;
        self.expression()?;
        self.build.field("rhs");
        self.build.close(mark, "assignment");
        Ok(())
    }

    /// `if A then B else if C then D else E`
    fn branches(&mut self) -> Bail<()> {
        let mut open: Vec<Mark> = Vec::new();
        let mut kind = "if";
        loop {
            open.push(self.mark()?);
            self.key()?;
            self.expression()?;
            self.build.field("condition");
            self.expect_word("then")?;
            if !self.closes() {
                self.part("then")?;
            }
            // A semicolon ends the whole statement.
            if self.ended() || !self.at_word("else") {
                break;
            }
            self.key()?;
            if self.at_word("if") {
                continue;
            }
            kind = "ifElse";
            if !self.closes() {
                self.part("else")?;
            }
            break;
        }
        while let Some(mark) = open.pop() {
            self.build.close(mark, kind);
            if !open.is_empty() {
                self.build.field("else");
            }
            kind = "ifElse";
        }
        Ok(())
    }

    /// `for I := 1 to N do ..`, `for Row in Rows do ..`
    fn loop_over(&mut self) -> Bail<&'static str> {
        self.key()?;
        let start = self.mark()?;
        if self.at_word("var") {
            let variable = self.mark()?;
            self.key()?;
            self.name("")?;
            if self.eat(":") {
                self.type_reference("type")?;
            }
            self.build.close(variable, "varAssignDef");
        } else {
            self.reference()?;
        }
        if self.at_word("in") {
            if self
                .build
                .last()
                .is_some_and(|last| last.kind == "varAssignDef")
            {
                super::beyond_grammar();
            }
            self.build.field("iterator");
            self.key()?;
            self.expression()?;
            // The grammar compares `Row in Rows` with what follows.
            if self
                .build
                .last()
                .is_some_and(|last| last.kind == "exprBinary")
            {
                super::beyond_grammar();
            }
            self.build.field("iterable");
            self.expect_word("do")?;
            self.inner()?;
            return Ok("foreach");
        }
        self.at(":=").then_some(()).ok_or(())?;
        self.assigned(start)?;
        self.build.field("start");
        matches!(self.word_at(self.pos), "to" | "downto")
            .then_some(())
            .ok_or(())?;
        self.key()?;
        self.expression()?;
        self.build.field("end");
        self.expect_word("do")?;
        self.inner()?;
        Ok("for")
    }

    /// `1, 3..5:`
    fn case_label(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expression_or_range()?;
        while self.eat(",") {
            self.expression_or_range()?;
        }
        self.expect(":")?;
        self.build.close(mark, "caseLabel");
        Ok(())
    }

    /// `case Kind of 1: A; 2, 3: B else C end`
    fn cases(&mut self) -> Bail<()> {
        self.key()?;
        self.expression()?;
        self.expect_word("of")?;
        while !self.closes() && !self.at_word("otherwise") {
            let mark = self.mark()?;
            self.case_label()?;
            self.build.field("label");
            self.inner()?;
            self.build.close(mark, "caseCase");
            (self.closes() || self.at_word("otherwise") || self.ended())
                .then_some(())
                .ok_or(())?;
        }
        if self.at_word("otherwise") {
            super::beyond_grammar();
        }
        if self.at_word("else") || self.at_word("otherwise") {
            self.key()?;
            self.eat(":");
            self.statements()?;
        }
        self.expect_word("end")
    }

    /// `try .. except on E: Exception do .. else .. end`
    fn attempt(&mut self) -> Bail<()> {
        self.key()?;
        self.listed("try")?;
        if self.eat_word("finally") {
            self.listed("finally")?;
            return self.expect_word("end");
        }
        self.expect_word("except")?;
        let mut handlers = 0;
        while self.at_word("on") && self.is_name(self.pos + 1) {
            let mark = self.mark()?;
            self.key()?;
            if self.sign_at(self.pos + 1) == ":" {
                self.name("variable")?;
                self.pass()?;
            }
            self.type_reference("exception")?;
            self.expect_word("do")?;
            self.inner()?;
            self.build.close(mark, "exceptionHandler");
            self.build.field("except");
            handlers += 1;
            (self.ended() || self.closes()).then_some(()).ok_or(())?;
        }
        if handlers == 0 {
            self.listed("except")?;
        } else if self.at_word("else") {
            let mark = self.mark()?;
            self.key()?;
            let first = self.pos;
            self.statements()?;
            // The grammar wants whole statements without labels there.
            let labeled = (first..self.pos).any(|at| self.sign_at(at) == ":");
            if labeled || !self.ended() {
                super::beyond_grammar();
            }
            self.build.close(mark, "exceptionElse");
            self.build.field("except");
        }
        self.expect_word("end")
    }

    /// `var Count: Integer := 1;` between statements.
    fn inline_variable(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        self.name("")?;
        while self.eat(",") {
            super::beyond_grammar();
            self.name("")?;
        }
        if self.eat(":") {
            if matches!(
                self.word_at(self.pos),
                "array" | "set" | "string" | "record"
            ) || self.spells_range()
            {
                super::beyond_grammar();
                self.a_type("type")?;
            } else {
                self.type_reference("type")?;
            }
        }
        if self.at(":=") {
            self.build.close(mark, "varAssignDef");
            self.assigned(mark)?;
        } else {
            self.build.close(mark, "varDef");
        }
        self.eat(";");
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    fn expression(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            let negated = std::mem::replace(&mut skim.negated, false);
            let result = skim.binary(0);
            skim.negated = negated;
            result
        })
    }

    /// `1..5` or a value
    fn expression_or_range(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expression()?;
        if self.eat("..") {
            self.expression()?;
            self.build.close(mark, "range");
        }
        Ok(())
    }

    fn binary(&mut self, least: u8) -> Bail<()> {
        let mark = self.mark()?;
        self.unary()?;
        loop {
            let text = self.text_of(self.pos);
            let negative = text == "not" && self.word_at(self.pos + 1) == "in";
            let sign = if negative { "in" } else { text };
            let Some(binds) = precedence(sign).filter(|&binds| binds > least) else {
                return Ok(());
            };
            if sign == "**" || negative {
                super::beyond_grammar();
            }
            if negative {
                self.pass()?;
            }
            self.build.field("lhs");
            self.key()?;
            if sign == "is" && self.at_word("not") {
                super::beyond_grammar();
                self.pass()?;
            }
            self.binary(binds)?;
            // The grammar waits for the `>` of a list of types.
            if sign == "<" && self.at(",") {
                super::beyond_grammar();
            }
            // `A < B > C` compares a comparison: these are types that `names_types` does not know.
            (sign != "<" || !self.at(">")).then_some(()).ok_or(())?;
            self.build.field("rhs");
            self.build.close(mark, "exprBinary");
        }
    }

    fn unary(&mut self) -> Bail<()> {
        let sign = self.text_of(self.pos);
        if !matches!(sign, "not" | "+" | "-" | "@") {
            return self.reference();
        }
        let mark = self.mark()?;
        self.key()?;
        let negated = std::mem::replace(&mut self.negated, true);
        self.deeper(Self::unary)?;
        self.negated = negated;
        self.build.field("operand");
        self.build.close(mark, "exprUnary");
        Ok(())
    }

    /// The name of a member, which may be a word of the language.
    fn member_name(&mut self, field: &'static str) -> Bail<()> {
        (self.kind(self.pos) == Some(Tok::Word))
            .then_some(())
            .ok_or(())?;
        self.leaf("identifier", field)
    }

    /// A value with everything behind it: `Rows[1].Load(2)^.Name`
    fn reference(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.operand()?;
        // The grammar ends the operand of `not` at the first `^`.
        let mut cut = false;
        loop {
            match self.sign_at(self.pos) {
                "." => {
                    self.build.field("lhs");
                    self.key()?;
                    if cut {
                        self.cut_differently();
                    }
                    if is_reserved(self.word_at(self.pos))
                        || matches!(self.word_at(self.pos), "true" | "false")
                    {
                        super::beyond_grammar();
                    }
                    self.member_name("rhs")?;
                    self.build.close(mark, "exprDot");
                }
                "^" => {
                    cut |= self.negated;
                    self.build.field("operand");
                    self.key()?;
                    self.build.close(mark, "exprUnary");
                }
                "[" => {
                    self.build.field("entity");
                    self.pass()?;
                    let list = self.mark()?;
                    loop {
                        self.expression_or_range()?;
                        // Free Pascal cuts a part out of an array.
                        if self.build.last().is_some_and(|last| last.kind == "range") {
                            super::beyond_grammar();
                        }
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.build.close(list, "exprArgs");
                    self.build.field("args");
                    self.expect("]")?;
                    self.build.close(mark, "exprSubscript");
                }
                "(" => {
                    self.build.field("entity");
                    self.pass()?;
                    if !self.at(")") {
                        self.arguments()?;
                    }
                    self.pass()?;
                    self.build.close(mark, "exprCall");
                }
                "<" if self.names_types() => {
                    self.build.field("entity");
                    self.key()?;
                    while !self.at(">") {
                        self.type_argument()?;
                        self.build.field("args");
                        self.separator(",", ">")?;
                    }
                    self.key()?;
                    self.build.close(mark, "exprTpl");
                }
                _ => return Ok(()),
            }
        }
    }

    /// `A, B:5:2` behind the opening bracket, up to the closing one.
    fn arguments(&mut self) -> Bail<()> {
        let list = self.mark()?;
        loop {
            self.expression()?;
            if self.at(":=") {
                // `Open(Name := 'a')` of an OLE object
                super::beyond_grammar();
                self.pass()?;
                self.expression()?;
            }
            if self.at(":") {
                let format = self.mark()?;
                while self.eat(":") {
                    self.expression()?;
                }
                self.build.close(format, "legacyFormat");
            }
            if !self.eat(",") {
                break;
            }
        }
        self.build.close(list, "exprArgs");
        self.build.field("args");
        self.at(")").then_some(()).ok_or(())
    }

    /// `<` opens types (`TList<TRow>.Create`) and compares nothing.
    fn names_types(&self) -> bool {
        let mut depth = 0_usize;
        let mut at = self.pos;
        loop {
            match self.sign_at(at) {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                "." | "," | "^" => {}
                _ if self.is_name(at) => {}
                _ => return false,
            }
            at += 1;
        }
        // Behind the `>` of a comparison stands a value.
        let value = self.is_name(at + 1)
            || matches!(self.kind(at + 1), Some(Tok::Number | Tok::Str))
            || matches!(self.text_of(at + 1), "nil" | "true" | "false" | "not" | "@");
        at > self.pos + 1 && !value
    }

    /// A type between `<` and `>` of an expression, with the nodes of an expression.
    fn type_argument(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("")?;
        loop {
            if self.at(".") {
                self.build.field("lhs");
                self.key()?;
                self.name("rhs")?;
                self.build.close(mark, "exprDot");
            } else if self.at("<") {
                self.build.field("entity");
                self.key()?;
                loop {
                    self.deeper(Self::type_argument)?;
                    self.build.field("args");
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect_key(">")?;
                self.build.close(mark, "exprTpl");
            } else {
                return Ok(());
            }
        }
    }

    fn operand(&mut self) -> Bail<()> {
        if matches!(self.sign_at(self.pos), ";" | "," | ")" | "]") {
            // `VERSION = {$I version.inc};`: the value stands in another file.
            return self.is_included().then(super::beyond_grammar).ok_or(());
        }
        let mark = self.mark()?;
        match self.kind(self.pos).ok_or(())? {
            Tok::Number => self.leaf("literalNumber", ""),
            Tok::Str => {
                let mut end = None;
                while let Some(part) = self.tok(self.pos).filter(|part| part.kind == Tok::Str) {
                    // Two texts side by side are none.
                    let quoted = self.text_of(self.pos).starts_with('\'');
                    (!quoted || end != Some(true)).then_some(()).ok_or(())?;
                    end = Some(quoted);
                    self.build.pass(part);
                    self.pos += 1;
                }
                self.build.close(mark, "literalString");
                Ok(())
            }
            // `^M`: a control character
            Tok::Punct if self.at("^") && self.word_at(self.pos + 1).len() == 1 => {
                super::beyond_grammar();
                self.pass()?;
                self.pass()?;
                self.build.close(mark, "literalString");
                Ok(())
            }
            Tok::Punct if self.eat("(") => {
                self.expression()?;
                self.expect(")")?;
                self.build.close(mark, "exprParens");
                Ok(())
            }
            Tok::Punct if self.eat("[") => {
                while !self.at("]") {
                    self.expression_or_range()?;
                    self.separator(",", "]")?;
                }
                self.pass()?;
                self.build.close(mark, "exprBrackets");
                Ok(())
            }
            Tok::Word => match self.text_of(self.pos) {
                "nil" | "true" | "false" => self.key(),
                "inherited" => {
                    self.key()?;
                    if self.is_name(self.pos) {
                        self.name("")?;
                    }
                    self.build.close(mark, "inherited");
                    Ok(())
                }
                "procedure" | "function" => self.lambda(),
                "specialize" if self.is_name(self.pos + 1) => {
                    self.key()?;
                    self.name("")
                }
                _ => self.name(""),
            },
            _ => Err(()),
        }
    }

    /// `function (A: Integer): Boolean begin .. end`
    fn lambda(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.key()?;
        if self.at("(") {
            self.arguments_of_head()?;
        }
        if self.eat(":") {
            self.type_reference("type")?;
        }
        self.deeper(|skim| skim.definitions(true))?;
        if self.at_word("asm") {
            self.assembly(false)?;
        } else {
            self.block(false)?;
        }
        self.build.field("body");
        self.build.close(mark, "lambda");
        Ok(())
    }
}

// ---- facts ----

/// The places of the query `pascal.scm` in a tree.
fn places<'a>(tree: &Tree<'a>, path: &str) -> Places<'a> {
    let mut places = Places::default();
    for (index, node) in tree.nodes.iter().enumerate() {
        match node.kind {
            "identifier" => {
                if let Some(parent) = tree.parent(index) {
                    typed(tree, path, index, parent, &mut places);
                    defined(tree, index, parent, &mut places);
                    used(tree, index, parent, &mut places);
                }
            }
            "program" => places.entry = true,
            "moduleName" => match tree.parent(index) {
                Some(parent) if tree.kind(parent) == "program" => places.defs.push(RawDef {
                    node: parent,
                    name: index,
                    kind: SymKind::Mod,
                    text: tree.text(index),
                    owner: None,
                }),
                Some(parent) if tree.kind(parent) == "declUses" => places.imports.push(Import {
                    spec: tree.text(index).into(),
                    line: node.line,
                    ..Import::default()
                }),
                _ => {}
            },
            "exprCall" => {
                let name = tree.child(index, "entity").filter(|&entity| {
                    tree.kind(entity) == "identifier"
                        && tree
                            .text(entity)
                            .eq_ignore_ascii_case("GetEnvironmentVariable")
                });
                let first = name.and_then(|_| {
                    let list = tree.child(index, "args")?;
                    tree.kids(list).first().map(|&first| first as usize)
                });
                if let Some(first) = first.filter(|&first| tree.kind(first) == "literalString") {
                    places.envs.push((engine::unquote(tree.text(first)), index));
                }
            }
            _ => {}
        }
    }
    places
}

fn in_section_of_class(tree: &Tree, node: usize) -> bool {
    tree.parent(node).is_some_and(|section| {
        tree.kind(section) == "declSection" && tree.parent_kind(section) == "declClass"
    })
}

/// The declared type of a variable, an argument or a field.
fn typed<'a>(tree: &Tree<'a>, path: &str, index: usize, parent: usize, places: &mut Places<'a>) {
    let around = tree.kind(parent);
    let variable = matches!(around, "declVar" | "declArg");
    let field = around == "declField" && in_section_of_class(tree, parent);
    if tree.nodes[index].field != "name" || !(variable || field) {
        return;
    }
    let Some(written) = tree
        .child(parent, "type")
        .filter(|&written| tree.kind(written) == "type")
    else {
        return;
    };
    let written = tree.text(written);
    let mut found = RawTyped {
        node: index,
        name: tree.text(index),
        type_name: String::new(),
    };
    if variable {
        found.type_name = engine::declared_type(path, written).unwrap_or_default();
        places.bindings.push(found);
    } else {
        found.type_name = engine::field_type(path, written);
        places.fields.push(found);
    }
}

/// What a name declares.
fn defined<'a>(tree: &Tree<'a>, index: usize, parent: usize, places: &mut Places<'a>) {
    let field = tree.nodes[index].field;
    let text = tree.text(index);
    let mut owner = None;
    let (node, kind) = match (tree.kind(parent), field) {
        ("declType", "name") => (parent, type_kind(tree, parent)),
        ("genericTpl", "entity") if tree.nodes[parent].field == "name" => {
            let around = tree.parent(parent).unwrap_or(parent);
            let kind = type_kind(tree, around).filter(|&kind| kind != SymKind::Enum);
            (around, kind)
        }
        ("declConst", "name") if tree.parent_kind(parent) == "declConsts" => {
            (parent, Some(SymKind::Const))
        }
        ("declProc", "name") if tree.nodes[parent].field == "header" => {
            (tree.parent(parent).unwrap_or(parent), Some(SymKind::Fn))
        }
        ("declProc", "name") => {
            let section = tree.parent(parent);
            let class = match section.map(|section| tree.kind(section)) {
                Some("declSection") => section.map_or("", |section| tree.parent_kind(section)),
                Some("declClass") => "declClass",
                _ => "",
            };
            let method = matches!(class, "declClass" | "declIntf");
            (parent, method.then_some(SymKind::Method))
        }
        // `function TRow.Load`: the head names the type.
        ("genericDot", "rhs") if tree.nodes[parent].field == "name" => {
            let head = tree.parent(parent).unwrap_or(parent);
            let type_name = tree.child(parent, "lhs").and_then(|before| {
                let last = match tree.kind(before) {
                    "genericTpl" => tree.child(before, "entity"),
                    "genericDot" => tree.child(before, "rhs"),
                    _ => Some(before),
                };
                last.filter(|&last| tree.kind(last) == "identifier")
            });
            owner = type_name.map(|name| tree.text(name));
            let written = tree.kind(head) == "declProc" && tree.nodes[head].field == "header";
            (
                tree.parent(head).unwrap_or(head),
                owner.filter(|_| written).map(|_| SymKind::Method),
            )
        }
        _ => return,
    };
    if let Some(kind) = kind {
        places.defs.push(RawDef {
            node,
            name: index,
            kind,
            text,
            owner,
        });
    }
}

/// What a declaration of a type makes, if it is a definition.
fn type_kind(tree: &Tree, declaration: usize) -> Option<SymKind> {
    let written = tree.child(declaration, "type")?;
    match tree.kind(written) {
        "declClass" => Some(SymKind::Class),
        "declIntf" => Some(SymKind::Iface),
        "type" => tree.child_of(written, "declEnum").map(|_| SymKind::Enum),
        _ => None,
    }
}

/// What a name uses.
fn used<'a>(tree: &Tree<'a>, index: usize, parent: usize, places: &mut Places<'a>) {
    let field = tree.nodes[index].field;
    let around = tree.parent(parent);
    let (outer, place) = (tree.parent_kind(parent), tree.nodes[parent].field);
    let mut qualifier = None;
    let mut arity = NO_ARITY;
    let bases = |list: Option<usize>| {
        list.is_some_and(|list| matches!(tree.kind(list), "declClass" | "declIntf"))
    };
    let kind = match (tree.kind(parent), field) {
        ("typeref", _) if place == "parent" && bases(around) => RefKind::Inherit,
        ("typerefTpl", "entity") => {
            let held = around.is_some_and(|around| {
                tree.nodes[around].field == "parent" && bases(tree.parent(around))
            });
            if held && outer == "typeref" {
                RefKind::Inherit
            } else {
                RefKind::Type
            }
        }
        ("typeref", _) => RefKind::Type,
        ("exprCall", "entity") => {
            arity = argument_count(tree, parent);
            RefKind::Call
        }
        ("statement", _) => RefKind::Call,
        ("inherited", _) => {
            let word = tree.kids(parent).first();
            qualifier = word.map(|&word| tree.text(word as usize));
            RefKind::Call
        }
        ("exprDot", "rhs") => {
            let called = match (outer, place) {
                ("exprCall", "entity") => {
                    arity = around.map_or(NO_ARITY, |call| argument_count(tree, call));
                    true
                }
                ("statement" | "exprArgs" | "exprBinary" | "exprUnary" | "exprParens", _) => true,
                ("assignment", "rhs")
                | ("exprDot", "lhs")
                | ("if" | "ifElse" | "while", "condition") => true,
                _ => false,
            };
            if !called {
                return;
            }
            let object = tree.child(parent, "lhs");
            qualifier = object.map(|object| tree.text(object));
            // `TList<T>.Create`: the generic type qualifies the call.
            if matches!((outer, place), ("exprCall", "entity") | ("statement", _))
                && let Some(entity) = object
                    .filter(|&object| tree.kind(object) == "exprTpl")
                    .and_then(|object| tree.child(object, "entity"))
                    .filter(|&entity| tree.kind(entity) == "identifier")
            {
                qualifier = Some(tree.text(entity));
            }
            RefKind::Call
        }
        ("assignment", "rhs")
        | ("exprArgs" | "exprBrackets", _)
        | ("exprBinary", "lhs" | "rhs")
        | ("if" | "ifElse", "condition")
        | ("exprUnary", "operand")
        | ("exprDot", "lhs") => RefKind::Value,
        _ => return,
    };
    if kind == RefKind::Inherit {
        arity = 0;
    }
    places.refs.push(RawRef {
        kind,
        node: index,
        name: tree.text(index),
        qualifier,
        arity,
    });
}

/// The arguments of a call; one without any says nothing.
fn argument_count(tree: &Tree, call: usize) -> u8 {
    let Some(list) = tree.child(call, "args") else {
        return NO_ARITY;
    };
    let arguments = tree.kids(list).iter().filter(|&&kid| {
        let kid = &tree.nodes[kid as usize];
        kid.named && kid.kind != "comment"
    });
    u8::try_from(arguments.count()).unwrap_or(NO_ARITY - 1)
}

/// The reads of constants and variables, as `tree_reads` finds them in the tree of the grammar.
fn read_constants(tree: &Tree, parsed: &mut Parsed) {
    // A read takes the spelling of its declaration.
    let spellings: FastMap<String, &str> = parsed
        .facts
        .symbols
        .iter()
        .filter(|symbol| matches!(symbol.kind(), SymKind::Var | SymKind::Const))
        .map(|symbol| (symbol.name.to_ascii_lowercase(), symbol.name.as_str()))
        .collect();
    let mut names: Vec<usize> = (0..tree.nodes.len())
        .filter(|&node| tree.kind(node) == "identifier")
        .collect();
    names.sort_unstable_by_key(|&node| tree.nodes[node].start);
    let mut reader = Reader::new(&parsed.spans, &parsed.facts);
    for name in names {
        let written = tree.text(name);
        let word = if spellings.is_empty() {
            written
        } else {
            let spelling = spellings.get(&written.to_ascii_lowercase());
            spelling.copied().unwrap_or(written)
        };
        let Some(parent) = tree.parent(name).filter(|_| reader.matters(word)) else {
            continue;
        };
        let node = &tree.nodes[name];
        let role = match (tree.kind(parent), node.field) {
            ("varAssignDef", _) => Role::Declared,
            (around, "name") if around.starts_with("decl") => Role::Declared,
            ("exprDot", "rhs") => {
                let owner = tree
                    .child(parent, "lhs")
                    .filter(|&owner| tree.kind(owner) == "identifier");
                if let Some(owner) = owner {
                    reader.member(tree.text(owner), word, node.start, node.line);
                    continue;
                }
                Role::Other
            }
            ("exprCall" | "exprTpl" | "typerefTpl" | "genericTpl", "entity")
            | ("declProp", "getter" | "setter" | "name")
            | ("genericDot" | "typeref" | "moduleName" | "goto" | "label" | "statement", _)
            | ("inherited" | "declLabels" | "declLabel" | "declExports", _) => Role::Other,
            _ => Role::Read,
        };
        reader.note(role, node.start, word, node.line);
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
}

#[cfg(all(test, feature = "lang-pascal"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives a Pascal file.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Pascal, path, Some(source))
                .expect("Pascal pack");
        let reads = crate::extract::tree_reads::hook(FileType::Pascal).expect("reads of Pascal");
        let post_parse = [reads, crate::extract::sql::post_parse];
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

    fn read(path: &str, source: &[u8]) -> Option<Parsed> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Pascal, path, Some(source))
                .expect("Pascal pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = read(path, source) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const FIXTURES: &[(&str, &str)] = &[
        ("empty.pas", ""),
        (
            "unit.pas",
            "// Sells rows.\nunit Store.Main;\n\ninterface\n\nuses SysUtils, Data.Rows;\n\nconst\n  { Of all }\n  Limit = 5; // at most\n  Names: array[0..1] of string = ('a', 'b');\n\nimplementation\n\nuses Classes;\n\ninitialization\n  Run;\nfinalization\n  Stop(Limit)\nend.\n",
        ),
        (
            "program.dpr",
            "program Shop;\nuses Forms;\nvar Row: TRow; A, B: Integer;\nbegin\n  Row.Open(1);\n  Run\nend.\n",
        ),
        (
            "classes.pas",
            "unit A; interface\ntype\n  // Keeps rows.\n  TStore = class(TBase, IStore)\n  strict private\n    FRow, FNext: TRow;\n    const Max = 3;\n  public\n    [Test]\n    procedure Open(const Path: string; Id: Integer = 1); virtual; abstract;\n    class function Make: TStore; static;\n    property Row: TRow read FRow write FRow; default;\n  end;\n  TEmpty = class;\nimplementation end.\n",
        ),
        (
            "types.pas",
            "unit A; interface\ntype\n  TKind = (One, Two = 5);\n  IRow = interface(IBase) ['{0-1}'] procedure Run; end;\n  TPoint = packed record X, Y: Double; case Byte of 0: (A: Word); 1, 2: (B: Word;); end;\n  TSet = set of TKind; PRow = ^TRow; TFile = file of TRow; TName = string[9];\n  TMeta = class of TStore; TList<T> = class(TBase<T>) end; TRows = Lib.TList<TRow>;\nimplementation end.\n",
        ),
        (
            "routines.pas",
            "unit A; interface\ntype TOn = procedure(A: TRow) of object; TGet = reference to function: TRow;\nfunction Load(var A; out B: TRow): TRow; stdcall;\nimplementation\nprocedure Late; forward;\nfunction Api(A: Byte): Byte; external 'k' name 'a';\nfunction TStore.Load(Id: Integer): TRow;\nvar I: Integer;\n  procedure Inner; begin Late; end;\nbegin\n  Inner;\nend;\nfunction TList<T>.Get: T; begin end;\nend.\n",
        ),
        (
            "helpers.pas",
            "unit A; interface\ntype THelp = class helper for TRow procedure Run; end;\n  TNum = record class operator Add(A, B: TNum): TNum; end;\nimplementation\nclass operator TNum.Add(A, B: TNum): TNum; begin end;\noperator + (A, B: TRow) R: TRow; begin R := A; end;\nend.\n",
        ),
        (
            "flow.pas",
            "procedure P; begin\n  if Ready then Run else if Row.Next then begin Stop; end else Fail;\n  while Row.Next do Inc(I);\n  repeat Read; until Done;\n  for I := First to Last - 1 do Load(I);\n  for Row in Rows do ;\n  with Row, Next do Clear;\n  case Kind of One, 2..3: Run; Two: ; else Stop; end;\n  L1: goto L1;\nend;\n",
        ),
        (
            "errors.pas",
            "procedure P; begin\n  try Run; except on E: EOne do Log(E); on ETwo do ; else Fail; end;\n  try finally Free; end;\n  try Run except Log end;\n  raise EOne.Create('no');\n  inherited; inherited Create(1);\nend;\n",
        ),
        (
            "values.pas",
            "procedure P; begin\n  A := B.C + -D * E.F(1)[2, X]^.G;\n  H := not I and (J in [K, 1..L]) or M.N;\n  O := @P; Q := R as TRow; (S as TRow).Run;\n  T := 'it''s' + #13#10; U := $FF - 1.5e3; V := nil;\n  W(X:5:2, Y.Z); Limit += 1;\nend;\n",
        ),
        (
            "generics.pas",
            "procedure P; begin\n  L := TList<TRow>.Create; TMap<A, B.C>.Run; M := Get<TRow>(1);\n  if A < B then C;\n  N := TMap<A, TList<B>>.Create(D);\nend;\n",
        ),
        (
            "lambdas.pas",
            "procedure P; begin\n  Run(procedure begin A; end, function(X: TRow): Byte begin Result := 1; end);\n  var Q := B; var R: TRow := C; var S: TRow;\n  for var I := 0 to 3 do D(I);\nend;\n",
        ),
        (
            "assembly.pas",
            "const Size = 4;\nfunction F: Integer; asm mov eax, Size; ret end;\nprocedure G; begin asm nop end; end;\n",
        ),
        (
            "conditions.pas",
            "unit A; interface\n{$ifdef X} uses B; {$endif}\nimplementation\nprocedure P;\n{$IFDEF A}\nbegin One; end;\n{$ELSE}\nbegin Two; end;\n{$ENDIF}\nprocedure Q; begin {$ifdef B} One; {$else} Two; {$endif} end;\nend.\n",
        ),
        (
            "reads.pas",
            "unit A; interface const MAX = 5; Other = Max; implementation\nprocedure P(max: Byte); begin Run(max); end;\nprocedure Q; begin X := Max; Limits.MAX := y[MAX]; end;\nend.\n",
        ),
        (
            "Tests.Store.pas",
            "unit A; interface type T = class published procedure TestOpen; end; implementation\nprocedure T.TestOpen; begin Q.Sql := 'SELECT id FROM rows'; GetEnvironmentVariable('HOME'); end;\nend.\n",
        ),
    ];

    const GIVEN_UP: &[&str] = &[
        "unit A; interface implementation",
        "unit A; interface type T = class procedure end; implementation end.",
        "procedure P; begin A B; end;",
        "procedure P; begin A := ; end;",
        "procedure P; begin if A then B C; end;",
        "procedure P; begin Run(A,); end;",
        "procedure P; begin A.; end;",
        "procedure P; begin case A of end end end;",
        "procedure P; begin A := 'open; end;",
        "procedure P; begin { open end;",
        "procedure P(A, ); begin end;",
        "var A Integer;",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in GIVEN_UP {
            if check("a.pas", source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=<.,:-", check)
    }

    /// The calls of a source with their receivers: `Row.Next.Load`.
    fn calls(source: &str) -> Result<Vec<String>, String> {
        let parsed =
            read("a.pas", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
        Ok(parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| match &reference.qualifier {
                Some(receiver) => format!("{receiver}.{}", reference.name),
                None => reference.name.to_string(),
            })
            .collect())
    }

    /// Statements that the grammar rejects still give their facts.
    #[test]
    fn statements_beyond_the_grammar_are_read() -> Result<(), String> {
        for statement in [
            "for var X in L do Load;",
            "try Load; except raise; end;",
            "X := 1E5 + %101; Load;",
            "1: Load;",
            "const X = 1; Load;",
            "var A, B: array of T; Load;",
            "case A of 1: ; otherwise Load; end;",
            "if A is not B then Load;",
            "A.Text := '''\n  it's\n  '''; Load;",
            "Load; asm mov @x, 'a' end;",
        ] {
            let source = format!("procedure P; begin {statement} end;");
            if calls(&source)? != ["Load"] {
                return Err(format!("{statement}: {:?}", calls(&source)?));
            }
        }
        Ok(())
    }

    /// The names of a source with their kinds.
    fn symbols(source: &str) -> Result<Vec<(String, SymKind)>, String> {
        let parsed =
            read("a.pas", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
        let symbols = parsed.facts.symbols.iter();
        Ok(symbols
            .map(|symbol| (symbol.name.to_string(), symbol.kind()))
            .collect())
    }

    /// Declarations that the grammar rejects still define their names.
    #[test]
    fn declarations_beyond_the_grammar_are_read() -> Result<(), String> {
        for declarations in [
            "uses A in 'A.pas'; const Limit = 1;",
            "type TId = type Integer; const Limit = 1;",
            "type TByte = 0..255; const Limit = 1;",
            "var Row: record X: Integer; end; const Limit = 1;",
            "procedure Run; safecall; external; const Limit = 1;",
            "type TMap<K: class, constructor; V> = record end; const Limit = 1;",
        ] {
            let source = format!("unit A; interface implementation {declarations} end.");
            let known = symbols(&source)?;
            let limit = ("Limit".to_owned(), SymKind::Const);
            if known.last() != Some(&limit) || known.len() > 2 {
                return Err(format!("{declarations}: {known:?}"));
            }
        }
        Ok(())
    }

    /// Every constant of a section is a symbol, every name of a list a field or a variable.
    #[test]
    fn lists_declare_every_name() -> Result<(), String> {
        let source = "unit A; interface const One = 1; Two = 2; type T = class private X, Y: TRow; Z: TLine; end; var P, Q: TRow; implementation end.";
        let parsed = read("a.pas", source.as_bytes()).ok_or("given up")?;
        let symbols: Vec<&str> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect();
        let bindings: Vec<&str> = parsed
            .facts
            .bindings
            .iter()
            .map(|binding| binding.name.as_str())
            .collect();
        let types: Vec<&[String]> = parsed
            .facts
            .fields
            .iter()
            .map(|fields| fields.types.as_slice())
            .collect();
        let expected = ["TRow".to_owned(), "TRow".to_owned(), "TLine".to_owned()];
        if symbols == ["One", "Two", "T"] && bindings == ["P", "Q"] && types == [&expected[..]] {
            Ok(())
        } else {
            Err(format!("{symbols:?} {bindings:?} {types:?}"))
        }
    }

    /// Branches that do not fit together: the first one is read, the rest of the file is kept.
    #[test]
    fn conditions_that_cut_a_statement_are_read() -> Result<(), String> {
        for (source, expected) in [
            (
                "uses {$ifdef A} B; {$else} C; {$endif}\nprocedure P; begin Load; end;",
                vec!["Load"],
            ),
            (
                "procedure P; begin {$ifdef A} if X then begin {$else} if Y then begin {$endif} Load; end; end;",
                vec!["Load"],
            ),
            (
                "{$ifdef A} procedure P(X: T); {$endif} {$ifdef B} procedure P; {$endif} begin Load; end;",
                vec!["Load"],
            ),
        ] {
            if calls(source)? != expected {
                return Err(format!("{source}: {:?}", calls(source)?));
            }
        }
        Ok(())
    }

    /// The receiver of a call starts behind the `not` in front of it.
    #[test]
    fn operators_are_no_part_of_a_receiver() -> Result<(), String> {
        let found = calls("procedure P; begin A := not Row^.Ready(1); end;")?;
        if found == ["Row^.Ready"] {
            Ok(())
        } else {
            Err(format!("{found:?}"))
        }
    }

    /// Pascal sources of the repository's fixtures.
    #[test]
    fn repository_fixtures_match_engine() -> Result<(), String> {
        let mut pending = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")];
        let mut files: Vec<PathBuf> = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path
                .extension()
                .is_some_and(|extension| extension == "pas" || extension == "dpr")
            {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err("no Pascal fixtures".to_owned());
        }
        for path in files {
            let source = std::fs::read(&path).map_err(|error| error.to_string())?;
            let name = path.to_string_lossy();
            if !check(&name, &source)? {
                return Err(format!("given up: {name}"));
            }
        }
        Ok(())
    }

    /// `READER_PROBE_ROOT=DIR cargo test --bins -- --ignored --nocapture pascal::differential_oracle::probe`
    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        for extension in ["pas", "dpr", "lpr", "dpk"] {
            probe(extension, check);
        }
    }
}
