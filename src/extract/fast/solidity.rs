//! Solidity reader: recursive descent over the tokens of `solidity_tokens` into the tree of
//! `tree`, with the facts of the tree-sitter engine (`queries/solidity.scm`) and of
//! `solidity_types`, or `None` for the engine. It reads 0.4 to 0.8 with inline assembly.
//!
//! The grammar binds `.`, `[` and `{` behind an operand looser than most operators: it reads
//! `!row.owner.active()` as a call on `!row.owner`. The reader follows the language there and
//! notes the place, so the oracle does not compare it.

use super::lexer::{Tok, Token};
use super::solidity_tokens;
use super::tree::{self, Builder, Mark, Places, RawDef, RawRef, RawTyped, Tokens, Tree};
use crate::domain::facts::{Import, NO_ARITY, RefKind, SymKind};
use crate::extract::engine::{self, Hooks, Parsed};
use crate::extract::solidity_types;

type Bail<T> = Result<T, ()>;

/// Extracts Solidity facts without tree-sitter, or returns `None` for the engine path.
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
    let tokens = solidity_tokens::tokens(source);
    if let Some(bad) = tokens.toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let tree = read(text, &tokens)?;
    let mut parsed = tree::assemble(&tree, path, hooks, places(&tree, path));
    solidity_types::add(text, (&tree, tree.root()), &mut parsed);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, tokens.comments(), &mut parsed.facts);
    }
    Some(parsed)
}

/// The tree of a file, or `None` where the reader gives it up.
fn read<'a>(text: &'a str, tokens: &'a Tokens) -> Option<Tree<'a>> {
    let mut skim = Skim {
        text,
        toks: &tokens.toks,
        pos: 0,
        build: Builder::new(text, tokens),
        tight: false,
        depth: 0,
    };
    if skim.file().is_err() {
        super::given_up(skim.tok(skim.pos).map_or(u32::MAX, |token| token.start));
        return None;
    }
    Some(skim.build.finish("source_file"))
}

struct Skim<'a> {
    text: &'a str,
    toks: &'a [Token],
    pos: usize,
    build: Builder<'a>,
    /// An operator stands in front of the operand, whose chain the grammar cuts.
    tight: bool,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

/// Words that name nothing in any version of the language.
fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "anonymous"
            | "as"
            | "assembly"
            | "break"
            | "constant"
            | "continue"
            | "contract"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "event"
            | "external"
            | "false"
            | "for"
            | "function"
            | "hex"
            | "if"
            | "import"
            | "indexed"
            | "interface"
            | "internal"
            | "is"
            | "library"
            | "mapping"
            | "memory"
            | "modifier"
            | "new"
            | "payable"
            | "pragma"
            | "private"
            | "public"
            | "pure"
            | "return"
            | "returns"
            | "storage"
            | "struct"
            | "throw"
            | "true"
            | "using"
            | "var"
            | "view"
            | "while"
    ) || is_primitive(word)
}

/// `address`, `uint256`, `bytes32`, `fixed128x18`
fn is_primitive(word: &str) -> bool {
    if matches!(
        word,
        "address"
            | "bool"
            | "string"
            | "var"
            | "byte"
            | "bytes"
            | "int"
            | "uint"
            | "fixed"
            | "ufixed"
    ) {
        return true;
    }
    let number = |text: &str| -> Option<u32> {
        (!text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    if let Some(size) = word.strip_prefix("bytes") {
        return number(size).is_some_and(|size| (1..=32).contains(&size));
    }
    let unsigned = word.strip_prefix('u').unwrap_or(word);
    if let Some(size) = unsigned.strip_prefix("int") {
        return number(size).is_some_and(|size| (8..=256).contains(&size) && size % 8 == 0);
    }
    let sizes = unsigned.strip_prefix("fixed");
    sizes
        .and_then(|sizes| sizes.split_once('x'))
        .is_some_and(|(all, behind)| {
            [all, behind]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

fn is_unit(word: &str) -> bool {
    matches!(
        word,
        "wei"
            | "szabo"
            | "finney"
            | "gwei"
            | "ether"
            | "seconds"
            | "minutes"
            | "hours"
            | "days"
            | "weeks"
            | "years"
    )
}

fn is_visibility(word: &str) -> bool {
    matches!(word, "public" | "internal" | "private" | "external")
}

fn is_mutability(word: &str) -> bool {
    matches!(word, "pure" | "view" | "payable")
}

fn is_location(word: &str) -> bool {
    matches!(word, "memory" | "storage" | "calldata")
}

/// How tight an operator between two operands binds.
fn precedence(sign: &str) -> Option<u8> {
    Some(match sign {
        "||" => 1,
        "&&" => 2,
        "==" | "!=" => 3,
        "<" | ">" | "<=" | ">=" => 4,
        "|" => 5,
        "^" => 6,
        "&" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        "**" => 11,
        _ => return None,
    })
}

fn is_assignment(sign: &str) -> bool {
    matches!(
        sign,
        "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "&=" | "|=" | ">>=" | "<<="
    )
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.toks.get(index)
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index)
            .and_then(|token| self.text.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    /// The word at this place, or nothing.
    fn word_at(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Tok::Word) {
            self.text_of(index)
        } else {
            ""
        }
    }

    /// The sign at this place, or nothing.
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

    fn eat(&mut self, sign: &str) -> bool {
        self.at(sign) && self.pass().is_ok()
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.at_word(word) && self.pass().is_ok()
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    /// Takes the next token as a named node.
    fn leaf(&mut self, kind: &'a str) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        self.build.leaf(token, kind, true);
        self.pos += 1;
        Ok(())
    }

    /// Takes the next token as a node that is named after itself.
    fn sign(&mut self) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        let text = self.text_of(self.pos);
        self.build.leaf(token, text, false);
        self.pos += 1;
        Ok(())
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
        self.leaf("identifier")?;
        self.build.field(field);
        Ok(())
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

    /// Notes that the grammar reads the text around this token in another way.
    fn cut_differently(&self, index: usize) {
        if let Some(token) = self.tok(index) {
            super::beyond_grammar_at(token.start as usize);
        }
    }
}

// ---- declarations ----

impl<'a> Skim<'a> {
    fn file(&mut self) -> Bail<()> {
        while self.pos < self.toks.len() {
            self.unit()?;
        }
        Ok(())
    }

    fn unit(&mut self) -> Bail<()> {
        match self.word_at(self.pos) {
            "pragma" => self.pragma(),
            "import" => self.import(),
            "abstract" | "contract" | "interface" | "library" => self.contract(),
            "function" if self.is_name(self.pos + 1) => self.function(),
            _ if self.declaration()? => Ok(()),
            _ => {
                let mark = self.mark()?;
                self.type_name()?;
                self.build.field("type");
                self.expect_word("constant")?;
                self.name("name")?;
                self.expect("=")?;
                self.expression()?;
                self.build.field("value");
                self.expect(";")?;
                self.build.close(mark, "constant_variable_declaration");
                Ok(())
            }
        }
    }

    /// What may stand in a file and in a contract.
    fn declaration(&mut self) -> Bail<bool> {
        let named = self.is_name(self.pos + 1);
        match self.word_at(self.pos) {
            "struct" => self.structure()?,
            "enum" => self.enumeration()?,
            "event" => self.event()?,
            "using" => self.using()?,
            "error" if named && self.sign_at(self.pos + 2) == "(" => self.error()?,
            "type" if named && self.word_at(self.pos + 2) == "is" => {
                let mark = self.mark()?;
                self.pass()?;
                self.name("name")?;
                self.pass()?;
                self.primitive()?;
                self.expect(";")?;
                self.build.close(mark, "user_defined_type_definition");
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `pragma solidity ^0.8.0;`, `pragma abicoder v2;`
    fn pragma(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        let subject = self.word_at(self.pos);
        self.pass()?;
        let mut value = String::new();
        while !self.at(";") {
            let known = match self.kind(self.pos).ok_or(())? {
                Tok::Punct => b"^~<>=|*-.".contains(&self.text_of(self.pos).as_bytes()[0]),
                _ => true,
            };
            known.then_some(()).ok_or(())?;
            let gap = self.pos.checked_sub(1).and_then(|last| self.tok(last));
            if gap.is_some_and(|last| self.tok(self.pos).is_some_and(|t| t.start > last.end)) {
                value.push(' ');
            }
            value.push_str(self.text_of(self.pos));
            self.pass()?;
        }
        let read = match subject {
            "" => false,
            "solidity" => is_version(&value),
            _ => !value.is_empty() && !value.contains(['^', '~', '<', '>', '=', '|', '*', '-']),
        };
        read.then_some(()).ok_or(())?;
        self.expect(";")?;
        self.build.close(mark, "pragma_directive");
        Ok(())
    }

    /// `import "a.sol";`, `import * as a from "a.sol";`, `import {A as B, C} from "a.sol";`
    fn import(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        let whole = self.kind(self.pos) == Some(Tok::Str);
        if whole {
            self.source()?;
            if self.eat_word("as") {
                self.name("alias")?;
            }
        } else if self.at("*") {
            self.sign()?;
            self.expect_word("as")?;
            self.name("alias")?;
        } else {
            self.expect("{")?;
            loop {
                self.name("import_name")?;
                if self.eat_word("as") {
                    self.name("alias")?;
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect("}")?;
        }
        if !whole {
            self.expect_word("from")?;
            self.source()?;
        }
        self.expect(";")?;
        self.build.close(mark, "import_directive");
        Ok(())
    }

    fn source(&mut self) -> Bail<()> {
        (self.kind(self.pos) == Some(Tok::Str))
            .then_some(())
            .ok_or(())?;
        self.leaf("string")?;
        self.build.field("source");
        Ok(())
    }

    fn contract(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let is_abstract = self.eat_word("abstract");
        let kind = match self.word_at(self.pos) {
            "contract" => "contract_declaration",
            "interface" if !is_abstract => "interface_declaration",
            "library" if !is_abstract => "library_declaration",
            _ => return Err(()),
        };
        self.pass()?;
        self.name("name")?;
        let (mut heritage, mut layout) = (
            kind == "library_declaration",
            kind != "contract_declaration",
        );
        loop {
            if !heritage && self.eat_word("is") {
                heritage = true;
                loop {
                    let base = self.mark()?;
                    self.path("user_defined_type")?;
                    self.build.field("ancestor");
                    if self.at("(") {
                        self.arguments()?;
                    }
                    self.build.close(base, "inheritance_specifier");
                    if !self.eat(",") {
                        break;
                    }
                }
            } else if !layout && self.at_word("layout") {
                layout = true;
                let place = self.mark()?;
                self.pass()?;
                self.expect_word("at")?;
                self.expression()?;
                self.build.close(place, "layout_specifier");
            } else {
                break;
            }
        }
        let body = self.mark()?;
        self.expect("{")?;
        while !self.eat("}") {
            self.member()?;
        }
        self.build.close(body, "contract_body");
        self.build.field("body");
        self.build.close(mark, kind);
        Ok(())
    }

    fn member(&mut self) -> Bail<()> {
        let called = self.sign_at(self.pos + 1) == "(";
        match self.word_at(self.pos) {
            "function" if !called || !self.names_variable() => self.function(),
            "modifier" => self.modifier(),
            "constructor" if called => self.constructor(),
            "fallback" | "receive" if called => self.fallback(),
            _ if self.declaration()? => Ok(()),
            _ => self.state_variable(),
        }
    }

    /// `function (uint) external returns (bool) check;` is a variable, `function () payable { }`
    /// the fallback of older versions.
    fn names_variable(&self) -> bool {
        let mut at = self.behind_bracket(self.pos + 1);
        let bare = self.is_name(at);
        while is_visibility(self.word_at(at)) || is_mutability(self.word_at(at)) {
            at += 1;
        }
        if self.word_at(at) == "returns" {
            at = self.behind_bracket(at + 1);
        }
        if self.sign_at(at) == "[" {
            return true;
        }
        while matches!(self.word_at(at), "constant" | "immutable" | "transient")
            || is_visibility(self.word_at(at))
        {
            at += 1;
        }
        let named = self.is_name(at) && matches!(self.sign_at(at + 1), ";" | "=");
        // The grammar takes a name directly behind the parameters for a modifier.
        if named && bare {
            super::beyond_grammar();
        }
        named
    }

    /// The place behind the bracket that opens here.
    fn behind_bracket(&self, from: usize) -> usize {
        let mut depth = 0_usize;
        let mut at = from;
        while let Some(token) = self.tok(at) {
            at += 1;
            if token.kind == Tok::Punct {
                match self.text_of(at - 1) {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if depth == 0 {
                break;
            }
        }
        at
    }

    fn structure(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        let body = self.mark()?;
        self.expect("{")?;
        loop {
            let member = self.mark()?;
            self.type_name()?;
            self.build.field("type");
            self.name("name")?;
            self.expect(";")?;
            self.build.close(member, "struct_member");
            if self.eat("}") {
                break;
            }
        }
        self.build.close(body, "struct_body");
        self.build.field("body");
        self.build.close(mark, "struct_declaration");
        Ok(())
    }

    fn enumeration(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        let body = self.mark()?;
        self.expect("{")?;
        while !self.at("}") {
            self.is_name(self.pos).then_some(()).ok_or(())?;
            self.leaf("enum_value")?;
            if !self.at("}") {
                self.expect(",")?;
                self.is_name(self.pos).then_some(()).ok_or(())?;
            }
        }
        self.pass()?;
        self.build.close(body, "enum_body");
        self.build.field("body");
        self.build.close(mark, "enum_declaration");
        Ok(())
    }

    /// The parts of a list in round brackets.
    fn list(&mut self, mut part: impl FnMut(&mut Self) -> Bail<()>) -> Bail<()> {
        self.expect("(")?;
        if self.eat(")") {
            return Ok(());
        }
        loop {
            part(self)?;
            if !self.eat(",") {
                return self.expect(")");
            }
        }
    }

    fn event(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        self.list(|skim| {
            let mark = skim.mark()?;
            skim.type_name()?;
            skim.build.field("type");
            skim.eat_word("indexed");
            if skim.is_name(skim.pos) {
                skim.name("name")?;
            }
            skim.build.close(mark, "event_parameter");
            Ok(())
        })?;
        self.eat_word("anonymous");
        self.expect(";")?;
        self.build.close(mark, "event_definition");
        Ok(())
    }

    fn error(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        self.list(|skim| {
            let mark = skim.mark()?;
            skim.type_name()?;
            skim.build.field("type");
            if skim.is_name(skim.pos) {
                skim.name("name")?;
            }
            skim.build.close(mark, "error_parameter");
            Ok(())
        })?;
        self.expect(";")?;
        self.build.close(mark, "error_declaration");
        Ok(())
    }

    /// `using Library for uint256;`, `using {plus as +, minus} for Amount global;`
    fn using(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        if self.eat("{") {
            loop {
                let alias = self.mark()?;
                self.path("user_defined_type")?;
                if self.eat_word("as") {
                    let known = precedence(self.sign_at(self.pos)).is_some() || self.at("~");
                    (known && !matches!(self.sign_at(self.pos), "||" | "&&" | "<<" | ">>" | "**"))
                        .then_some(())
                        .ok_or(())?;
                    self.leaf("user_definable_operator")?;
                }
                self.build.close(alias, "using_alias");
                if !self.eat(",") {
                    break;
                }
            }
            self.expect("}")?;
        } else {
            self.path("type_alias")?;
        }
        self.expect_word("for")?;
        if self.at("*") {
            self.leaf("any_source_type")?;
        } else {
            self.type_name()?;
        }
        self.build.field("source");
        if self.at_word("global") {
            self.sign()?;
        }
        self.expect(";")?;
        self.build.close(mark, "using_directive");
        Ok(())
    }

    fn state_variable(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.type_name()?;
        self.build.field("type");
        loop {
            let ends = matches!(self.sign_at(self.pos + 1), ";" | "=");
            match self.word_at(self.pos) {
                word if is_visibility(word) => {
                    self.leaf("visibility")?;
                    self.build.field("visibility");
                }
                "constant" => self.pass()?,
                "override" if !ends => self.overriding()?,
                "immutable" if !ends => self.leaf("immutable")?,
                "transient" if !ends => {
                    self.leaf("state_location")?;
                    self.build.field("location");
                }
                word => {
                    // Older versions take these words for names.
                    if matches!(word, "override" | "immutable" | "transient") {
                        super::beyond_grammar();
                    }
                    break;
                }
            }
        }
        self.name("name")?;
        if self.eat("=") {
            self.expression()?;
            self.build.field("value");
        }
        self.expect(";")?;
        self.build.close(mark, "state_variable_declaration");
        Ok(())
    }

    /// `override(Base, Library.Other)`
    fn overriding(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        if self.eat("(") {
            loop {
                self.path("user_defined_type")?;
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        self.build.close(mark, "override_specifier");
        Ok(())
    }

    fn parameter(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.type_name()?;
        self.build.field("type");
        if is_location(self.word_at(self.pos)) {
            self.pass()?;
        }
        if self.is_name(self.pos) {
            self.name("name")?;
        }
        self.build.close(mark, "parameter");
        Ok(())
    }

    fn function(&mut self) -> Bail<()> {
        if !self.is_name(self.pos + 1) {
            return self.fallback();
        }
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        self.list(Self::parameter)?;
        while self.attribute()? {}
        if self.at_word("returns") {
            let results = self.mark()?;
            self.pass()?;
            self.list(Self::parameter)?;
            self.build.close(results, "return_type_definition");
            self.build.field("return_type");
        }
        self.body_or_end()?;
        self.build.close(mark, "function_definition");
        Ok(())
    }

    /// `fallback() external { }`, `receive() external payable { }`, `function () payable { }`
    fn fallback(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.sign()?;
        self.list(Self::parameter)?;
        loop {
            // The grammar reads the word of 0.4 for `view` as part of a variable here.
            if self.at_word("constant") {
                super::beyond_grammar();
            }
            if !self.attribute()? {
                break;
            }
        }
        if self.eat_word("returns") {
            self.list(Self::parameter)?;
        }
        self.body_or_end()?;
        self.build.close(mark, "fallback_receive_definition");
        Ok(())
    }

    /// One word behind the parameters of a function; false when there is none left.
    fn attribute(&mut self) -> Bail<bool> {
        match self.word_at(self.pos) {
            word if is_visibility(word) => self.leaf("visibility")?,
            word if is_mutability(word) => self.leaf("state_mutability")?,
            // The word of 0.4 for `view`, which the grammar takes for a modifier.
            "constant" => {
                self.cut_differently(self.pos);
                self.leaf("state_mutability")?;
            }
            "virtual" => self.leaf("virtual")?,
            "override" => self.overriding()?,
            _ if self.is_name(self.pos) => self.invocation()?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `onlyOwner`, `Base(1)`, `Library.guard(row)`
    fn invocation(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.names()?;
        if self.at("(") {
            self.arguments()?;
        }
        self.build.close(mark, "modifier_invocation");
        Ok(())
    }

    fn body_or_end(&mut self) -> Bail<()> {
        if self.eat(";") {
            return Ok(());
        }
        self.function_body()
    }

    fn function_body(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expect("{")?;
        self.statements()?;
        self.build.close(mark, "function_body");
        self.build.field("body");
        Ok(())
    }

    fn modifier(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.name("name")?;
        if self.at("(") {
            self.list(Self::parameter)?;
        }
        loop {
            match self.word_at(self.pos) {
                "virtual" => self.leaf("virtual")?,
                "override" => self.overriding()?,
                _ => break,
            }
        }
        self.body_or_end()?;
        self.build.close(mark, "modifier_definition");
        Ok(())
    }

    fn constructor(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.sign()?;
        self.list(Self::parameter)?;
        loop {
            match self.word_at(self.pos) {
                "internal" | "public" | "payable" => self.pass()?,
                _ if self.is_name(self.pos) => self.invocation()?,
                _ => break,
            }
        }
        self.function_body()?;
        self.build.close(mark, "constructor_definition");
        Ok(())
    }
}

/// `^0.8.0`, `>=0.5.0 <0.9.0`, `0.7.0 - 0.8.x || ^0.9`
fn is_version(text: &str) -> bool {
    let text = text.trim();
    let number = |text: &str| {
        let mut parts = 0;
        let read = text.split('.').all(|part| {
            parts += 1;
            matches!(part, "*" | "x" | "X")
                || !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
        });
        read && parts <= 3
    };
    if let Some(quoted) = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    {
        return number(quoted);
    }
    let one = |text: &str| -> bool {
        if let Some((from, to)) = text.split_once('-') {
            return number(from.trim()) && number(to.trim());
        }
        let mut rest = text.trim_start();
        let mut parts = 0;
        while !rest.is_empty() {
            let bare = ["<=", ">=", "<", ">", "^", "~", "="]
                .iter()
                .find_map(|sign| rest.strip_prefix(sign))
                .unwrap_or(rest)
                .trim_start();
            let end = bare
                .find(|ch: char| ch.is_whitespace() || "<>=^~".contains(ch))
                .unwrap_or(bare.len());
            if !number(&bare[..end]) {
                return false;
            }
            parts += 1;
            rest = bare[end..].trim_start();
        }
        parts > 0
    };
    let read = text.split("||").all(one);
    if read && text.contains(['x', 'X']) {
        super::beyond_grammar();
    }
    read
}

// ---- types ----

impl<'a> Skim<'a> {
    /// `Library.Row` as nodes side by side.
    fn names(&mut self) -> Bail<()> {
        self.name("")?;
        while self.eat(".") {
            self.name("")?;
        }
        Ok(())
    }

    fn path(&mut self, kind: &'static str) -> Bail<()> {
        let mark = self.mark()?;
        self.names()?;
        self.build.close(mark, kind);
        Ok(())
    }

    fn primitive(&mut self) -> Bail<()> {
        is_primitive(self.word_at(self.pos))
            .then_some(())
            .ok_or(())?;
        let mark = self.mark()?;
        let address = self.at_word("address");
        self.pass()?;
        if address {
            self.eat_word("payable");
        }
        self.build.close(mark, "primitive_type");
        Ok(())
    }

    fn type_name(&mut self) -> Bail<()> {
        self.deeper(Self::written_type)
    }

    /// `uint256`, `Library.Row[3][]`, `mapping(address owner => uint)`, `function (uint) external`
    fn written_type(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        match self.word_at(self.pos) {
            "mapping" => {
                self.pass()?;
                self.expect("(")?;
                if is_primitive(self.word_at(self.pos)) {
                    self.primitive()?;
                } else {
                    self.path("user_defined_type")?;
                }
                self.build.field("key_type");
                if self.is_name(self.pos) {
                    self.name("key_identifier")?;
                }
                self.expect("=>")?;
                self.type_name()?;
                self.build.field("value_type");
                if self.is_name(self.pos) {
                    self.name("value_identifier")?;
                }
                self.expect(")")?;
            }
            "function" => {
                self.sign()?;
                self.list(Self::parameter)?;
                loop {
                    match self.word_at(self.pos) {
                        word if is_visibility(word) => self.leaf("visibility")?,
                        word if is_mutability(word) => self.leaf("state_mutability")?,
                        _ => break,
                    }
                }
                if self.eat_word("returns") {
                    self.list(|skim| {
                        let mark = skim.mark()?;
                        skim.type_name()?;
                        skim.build.field("type");
                        if is_location(skim.word_at(skim.pos)) {
                            skim.pass()?;
                        }
                        skim.build.close(mark, "return_parameter");
                        Ok(())
                    })?;
                }
            }
            word if is_primitive(word) => self.primitive()?,
            _ => self.path("user_defined_type")?,
        }
        self.build.close(mark, "type_name");
        while self.at("[") {
            self.sign()?;
            if !self.at("]") {
                self.expression()?;
            }
            self.expect("]")?;
            self.build.close(mark, "type_name");
        }
        Ok(())
    }

    /// A type and a name start here: `Row[] memory rows`, not `rows[1] = 2`.
    fn declares(&self, from: usize) -> bool {
        let mut at = from;
        match self.word_at(at) {
            "mapping" | "function" => return true,
            "address" if self.word_at(at + 1) == "payable" => at += 2,
            word if is_primitive(word) => at += 1,
            _ => {
                if !self.is_name(at) {
                    return false;
                }
                at += 1;
                while self.sign_at(at) == "." && self.is_name(at + 1) {
                    at += 2;
                }
            }
        }
        while self.sign_at(at) == "[" {
            at = self.behind_bracket(at);
        }
        is_location(self.word_at(at)) || self.is_name(at)
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    /// The statements up to the brace that closes them.
    fn statements(&mut self) -> Bail<()> {
        while !self.eat("}") {
            self.statement()?;
        }
        Ok(())
    }

    fn statement(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.deeper(Self::bare_statement)?;
        self.build.close(mark, "statement");
        Ok(())
    }

    fn block(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.at_word("unchecked") {
            self.leaf("unchecked")?;
        }
        self.expect("{")?;
        self.statements()?;
        self.build.close(mark, "block_statement");
        Ok(())
    }

    fn condition(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.expression()?;
        self.expect(")")
    }

    fn bare_statement(&mut self) -> Bail<()> {
        if self.at("{") {
            return self.block();
        }
        let next = self.sign_at(self.pos + 1);
        let mark = self.mark()?;
        let kind = match self.word_at(self.pos) {
            "unchecked" if next == "{" => return self.block(),
            "if" => return self.branches(),
            "for" => {
                self.pass()?;
                self.expect("(")?;
                if !self.eat(";") {
                    self.simple()?;
                }
                if !self.eat(";") {
                    self.expression_statement()?;
                }
                if !self.at(")") {
                    self.expression()?;
                }
                self.expect(")")?;
                self.statement()?;
                "for_statement"
            }
            "while" => {
                self.pass()?;
                self.condition()?;
                self.statement()?;
                "while_statement"
            }
            "do" => {
                self.pass()?;
                self.statement()?;
                self.expect_word("while")?;
                self.condition()?;
                self.expect(";")?;
                "do_while_statement"
            }
            "continue" => {
                self.pass()?;
                self.expect(";")?;
                "continue_statement"
            }
            "break" => {
                self.pass()?;
                self.expect(";")?;
                "break_statement"
            }
            "return" => {
                self.pass()?;
                if !self.at(";") {
                    self.expression()?;
                }
                self.expect(";")?;
                "return_statement"
            }
            // The grammar takes the word of 0.4 for a variable.
            "throw" => {
                self.cut_differently(self.pos);
                self.pass()?;
                self.expect(";")?;
                "throw_statement"
            }
            "emit" if self.is_name(self.pos + 1) => {
                self.pass()?;
                self.path_expression()?;
                self.build.field("name");
                self.arguments()?;
                self.expect(";")?;
                "emit_statement"
            }
            "revert" if matches!(next, "(" | ";") || self.is_name(self.pos + 1) => {
                self.reversal()?;
                "revert_statement"
            }
            "try" if next != "=" => {
                self.attempt()?;
                "try_statement"
            }
            "assembly" => {
                self.assembly()?;
                "assembly_statement"
            }
            word => {
                // Older versions take these words for names.
                if matches!(word, "unchecked" | "emit" | "revert" | "try") {
                    super::beyond_grammar();
                }
                return self.simple();
            }
        };
        self.build.close(mark, kind);
        Ok(())
    }

    /// `if (a) { .. } else if (b) { .. } else { .. }`
    fn branches(&mut self) -> Bail<()> {
        let mut open: Vec<Mark> = Vec::new();
        loop {
            open.push(self.mark()?);
            self.pass()?;
            self.condition()?;
            self.statement()?;
            if !self.eat_word("else") {
                break;
            }
            if !self.at_word("if") {
                self.statement()?;
                break;
            }
        }
        while let Some(mark) = open.pop() {
            self.build.close(mark, "if_statement");
            if !open.is_empty() {
                self.build.close(mark, "statement");
            }
        }
        Ok(())
    }

    /// `revert("reason");`, `revert Library.Failed(1);`, `revert();`
    fn reversal(&mut self) -> Bail<()> {
        self.pass()?;
        if self.at("(") && self.sign_at(self.pos + 1) != ")" {
            self.expression()?;
            self.build.field("error");
            return self.expect(";");
        }
        if !self.at("(") && !self.at(";") {
            self.path_expression()?;
            self.build.field("error");
            self.at("(").then_some(()).ok_or(())?;
        }
        if self.at("(") {
            let mark = self.mark()?;
            self.arguments()?;
            self.build.close(mark, "revert_arguments");
        }
        self.expect(";")
    }

    /// `try row.load(1) returns (uint a) { .. } catch Error(string memory why) { .. }`
    fn attempt(&mut self) -> Bail<()> {
        self.pass()?;
        self.expression()?;
        self.build.field("attempt");
        if self.eat_word("returns") {
            self.list(Self::parameter)?;
        }
        self.block()?;
        self.build.field("body");
        loop {
            let mark = self.mark()?;
            self.expect_word("catch")?;
            if !self.at("{") {
                if !self.at("(") {
                    self.name("")?;
                }
                self.list(Self::parameter)?;
            }
            self.block()?;
            self.build.field("body");
            self.build.close(mark, "catch_clause");
            if !self.at_word("catch") {
                return Ok(());
            }
        }
    }

    /// A declaration of variables or an expression, with its semicolon.
    fn simple(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let grouped = self.at("(") && self.declares_group();
        if grouped || self.at_word("var") && self.sign_at(self.pos + 1) == "(" {
            let group = self.mark()?;
            let untyped = self.eat_word("var");
            self.expect("(")?;
            while !self.eat(")") {
                if !self.at(",") {
                    if untyped {
                        self.name("")?;
                    } else {
                        self.variable()?;
                    }
                }
                if !self.at(")") {
                    self.expect(",")?;
                }
            }
            self.build.close(group, "variable_declaration_tuple");
            self.expect("=")?;
        } else if self.declares(self.pos) {
            self.variable()?;
            if self.eat(";") {
                self.build.close(mark, "variable_declaration_statement");
                return Ok(());
            }
            self.expect("=")?;
        } else if self.at("(") && self.sign_at(self.pos + 1) == ")" {
            return Err(());
        } else {
            return self.expression_statement();
        }
        self.expression()?;
        self.build.field("value");
        self.expect(";")?;
        self.build.close(mark, "variable_declaration_statement");
        Ok(())
    }

    /// `(uint a, , Row memory b) = ..`, `(, ) = ..`
    fn declares_group(&self) -> bool {
        let mut at = self.pos + 1;
        while self.sign_at(at) == "," {
            at += 1;
        }
        self.declares(at)
            || at > self.pos + 1 && self.sign_at(at) == ")" && self.sign_at(at + 1) == "="
    }

    fn variable(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        // The grammar knows no longer paths in front of a variable.
        if self.sign_at(self.pos + 1) == "." && self.sign_at(self.pos + 3) == "." {
            super::beyond_grammar();
        }
        self.type_name()?;
        self.build.field("type");
        if is_location(self.word_at(self.pos)) {
            self.pass()?;
        }
        self.name("name")?;
        self.build.close(mark, "variable_declaration");
        Ok(())
    }

    fn expression_statement(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expression()?;
        self.expect(";")?;
        self.build.close(mark, "expression_statement");
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// Reads something in brackets, where no operator in front reaches in.
    fn loosely<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let tight = std::mem::replace(&mut self.tight, false);
        let result = read(self);
        self.tight = tight;
        result
    }

    /// Reads the operand behind an operator.
    fn tightly<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let tight = std::mem::replace(&mut self.tight, true);
        let result = read(self);
        self.tight = tight;
        result
    }

    /// Closes an operation with the node that wraps every expression.
    fn wrap(&mut self, mark: Mark, kind: &'static str) {
        self.build.close(mark, kind);
        self.build.close(mark, "expression");
    }

    fn expression(&mut self) -> Bail<()> {
        self.deeper(|skim| skim.loosely(Self::assignment))
    }

    fn assignment(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.binary(0)?;
        if self.at("?") {
            if self.tight {
                self.cut_differently(self.pos);
            }
            self.pass()?;
            self.expression()?;
            self.expect(":")?;
            self.deeper(|skim| skim.tightly(Self::assignment))?;
            self.wrap(mark, "ternary_expression");
        }
        let sign = self.sign_at(self.pos);
        if is_assignment(sign) {
            if self.tight {
                self.cut_differently(self.pos);
            }
            self.build.field("left");
            self.pass()?;
            self.expression()?;
            self.build.field("right");
            self.wrap(
                mark,
                if sign == "=" {
                    "assignment_expression"
                } else {
                    "augmented_assignment_expression"
                },
            );
        }
        Ok(())
    }

    fn binary(&mut self, least: u8) -> Bail<()> {
        let mark = self.mark()?;
        self.unary()?;
        while let Some(binds) = precedence(self.sign_at(self.pos)).filter(|&binds| binds > least) {
            self.build.field("left");
            self.sign()?;
            self.build.field("operator");
            self.tightly(|skim| skim.binary(binds))?;
            self.build.field("right");
            self.wrap(mark, "binary_expression");
        }
        Ok(())
    }

    fn unary(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let sign = self.sign_at(self.pos);
        let kind = match sign {
            "-" | "!" | "~" => "unary_expression",
            "++" | "--" => "update_expression",
            // Up to 0.4.
            "+" => {
                super::beyond_grammar();
                "unary_expression"
            }
            _ if self.at_word("delete") => "unary_expression",
            _ => return self.chain(),
        };
        self.sign()?;
        self.build.field("operator");
        self.deeper(|skim| skim.tightly(Self::unary))?;
        self.build.field("argument");
        self.wrap(mark, kind);
        Ok(())
    }

    /// `Library.Row.Failed` as the expression that the grammar makes of it.
    fn path_expression(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("")?;
        let mut bare = true;
        while self.at(".") {
            self.member_of(mark)?;
            bare = false;
        }
        if bare {
            self.build.close(mark, "expression");
        }
        Ok(())
    }

    /// `.name` behind the object that was read last, which has no node around it as a single name.
    fn member_of(&mut self, mark: Mark) -> Bail<()> {
        if self.tight {
            self.cut_differently(self.pos);
            self.cut_differently(self.pos + 1);
        }
        self.build.field("object");
        self.pass()?;
        // `call.address` of an external function
        (self.is_name(self.pos) || self.at_word("address"))
            .then_some(())
            .ok_or(())?;
        self.leaf("identifier")?;
        self.build.field("property");
        self.wrap(mark, "member_expression");
        Ok(())
    }

    /// A value with everything behind it: `rows[1].load{value: 2}(3)++`.
    fn chain(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let mut bare = self.operand()?;
        loop {
            let sign = self.sign_at(self.pos);
            if sign == "." {
                self.member_of(mark)?;
                bare = false;
                continue;
            }
            if bare {
                self.build.close(mark, "expression");
                bare = false;
            }
            match sign {
                "[" => {
                    if self.tight {
                        self.cut_differently(self.pos);
                    }
                    self.build.field("base");
                    self.pass()?;
                    let kind = self.element()?;
                    self.wrap(mark, kind);
                }
                "(" => {
                    self.build.field("function");
                    self.arguments()?;
                    self.wrap(mark, "call_expression");
                }
                "{" if self.is_name(self.pos + 1) && self.sign_at(self.pos + 2) == ":" => {
                    if self.tight {
                        self.cut_differently(self.pos);
                    }
                    self.build.field("type");
                    self.pass()?;
                    self.assigned("struct_field_assignment")?;
                    self.wrap(mark, "struct_expression");
                }
                "++" | "--" => {
                    self.build.field("argument");
                    self.sign()?;
                    self.build.field("operator");
                    self.wrap(mark, "update_expression");
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }
    }

    /// `[1]`, `[1:2]`, `[]` behind the opening bracket.
    fn element(&mut self) -> Bail<&'static str> {
        let mut kind = "array_access";
        if !self.at(":") && !self.at("]") {
            self.expression()?;
            self.build
                .field(if self.at(":") { "from" } else { "index" });
        }
        if self.eat(":") {
            kind = "slice_access";
            if !self.at("]") {
                self.expression()?;
                self.build.field("to");
            }
        }
        self.expect("]")?;
        Ok(kind)
    }

    /// `name: value, other: 2}` behind the opening brace.
    fn assigned(&mut self, kind: &'static str) -> Bail<()> {
        loop {
            let mark = self.mark()?;
            self.name("name")?;
            self.expect(":")?;
            self.expression()?;
            self.build.field("value");
            self.build.close(mark, kind);
            if !self.eat(",") {
                return self.expect("}");
            }
        }
    }

    /// `(a, b)`, `({name: a})`
    fn arguments(&mut self) -> Bail<()> {
        if self.at("(") && self.sign_at(self.pos + 1) == "{" {
            self.pass()?;
            let mark = self.mark()?;
            self.pass()?;
            if !self.eat("}") {
                self.assigned("call_struct_argument")?;
            }
            self.build.close(mark, "call_argument");
            return self.expect(")");
        }
        self.list(|skim| {
            let mark = skim.mark()?;
            skim.expression()?;
            skim.build.close(mark, "call_argument");
            Ok(())
        })
    }

    /// The start of a chain; true for a single name, which has no node around it yet.
    fn operand(&mut self) -> Bail<bool> {
        let mark = self.mark()?;
        let kind = match self.kind(self.pos).ok_or(())? {
            Tok::Number => {
                self.pass()?;
                if is_unit(self.word_at(self.pos)) {
                    self.leaf("number_unit")?;
                }
                "number_literal"
            }
            Tok::Str => {
                while self.kind(self.pos) == Some(Tok::Str) {
                    self.leaf("string")?;
                }
                "string_literal"
            }
            Tok::RawStr => {
                let unicode = self.text_of(self.pos).starts_with('u');
                while self.kind(self.pos) == Some(Tok::RawStr)
                    && self.text_of(self.pos).starts_with('u') == unicode
                {
                    self.pass()?;
                }
                if unicode {
                    "unicode_string_literal"
                } else {
                    "hex_string_literal"
                }
            }
            Tok::Punct if self.eat("(") => self.group()?,
            Tok::Punct if self.eat("[") => {
                loop {
                    self.expression()?;
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect("]")?;
                "inline_array_expression"
            }
            Tok::Word => {
                let called = self.sign_at(self.pos + 1) == "(";
                match self.text_of(self.pos) {
                    "true" | "false" => {
                        self.pass()?;
                        "boolean_literal"
                    }
                    "new" => {
                        self.pass()?;
                        // The grammar ends the type at the first point.
                        let mut at = self.pos + 1;
                        if self.sign_at(at) == "." {
                            self.cut_differently(self.pos);
                        }
                        while self.sign_at(at) == "." {
                            self.cut_differently(at);
                            self.cut_differently(at + 1);
                            at += 2;
                        }
                        self.type_name()?;
                        self.build.field("name");
                        "new_expression"
                    }
                    "type" if called => {
                        self.pass()?;
                        self.pass()?;
                        self.type_name()?;
                        self.expect(")")?;
                        "meta_type_expression"
                    }
                    "payable" if called => {
                        self.pass()?;
                        self.arguments()?;
                        "payable_conversion_expression"
                    }
                    word if is_primitive(word) && word != "var" => {
                        self.primitive()?;
                        if !self.at("(") {
                            self.build.close(mark, "expression");
                            return Ok(false);
                        }
                        self.arguments()?;
                        "type_cast_expression"
                    }
                    word => {
                        // Older versions take these words for names.
                        if matches!(word, "type" | "unicode") {
                            super::beyond_grammar();
                        }
                        self.name("")?;
                        return Ok(true);
                    }
                }
            }
            _ => return Err(()),
        };
        self.wrap(mark, kind);
        Ok(false)
    }

    /// `a)` and `a, , b)` behind the opening bracket.
    fn group(&mut self) -> Bail<&'static str> {
        let mut kind = "parenthesized_expression";
        if self.at(")") {
            kind = "tuple_expression";
        }
        while !self.eat(")") {
            if !self.at(",") {
                self.expression()?;
            }
            if self.eat(",") {
                kind = "tuple_expression";
            } else if !self.at(")") {
                return Err(());
            }
        }
        Ok(kind)
    }
}

// ---- assembly ----

fn is_yul_word(word: &str) -> bool {
    matches!(
        word,
        "break"
            | "case"
            | "continue"
            | "default"
            | "false"
            | "for"
            | "function"
            | "hex"
            | "if"
            | "leave"
            | "let"
            | "switch"
            | "true"
    )
}

/// The instructions that the grammar reads as such, so no variable has their name there.
fn is_instruction(word: &str) -> bool {
    matches!(
        word,
        "stop"
            | "add"
            | "sub"
            | "mul"
            | "div"
            | "sdiv"
            | "mod"
            | "smod"
            | "exp"
            | "not"
            | "lt"
            | "gt"
            | "slt"
            | "sgt"
            | "eq"
            | "iszero"
            | "and"
            | "or"
            | "xor"
            | "byte"
            | "shl"
            | "shr"
            | "sar"
            | "addmod"
            | "mulmod"
            | "signextend"
            | "keccak256"
            | "pop"
            | "mload"
            | "mcopy"
            | "tload"
            | "tstore"
            | "mstore"
            | "mstore8"
            | "sload"
            | "sstore"
            | "msize"
            | "gas"
            | "address"
            | "balance"
            | "selfbalance"
            | "caller"
            | "callvalue"
            | "calldataload"
            | "calldatasize"
            | "calldatacopy"
            | "extcodesize"
            | "extcodecopy"
            | "returndatasize"
            | "returndatacopy"
            | "extcodehash"
            | "create"
            | "create2"
            | "call"
            | "callcode"
            | "delegatecall"
            | "staticcall"
            | "return"
            | "revert"
            | "selfdestruct"
            | "invalid"
            | "log0"
            | "log1"
            | "log2"
            | "log3"
            | "log4"
            | "chainid"
            | "origin"
            | "gasprice"
            | "blockhash"
            | "blobhash"
            | "basefee"
            | "blobfee"
            | "coinbase"
            | "timestamp"
            | "number"
            | "difficulty"
            | "gaslimit"
            | "prevrandao"
            | "blobbasefee"
    )
}

/// Yul has names of its own and states no facts: its tokens leave no nodes.
impl Skim<'_> {
    /// `assembly "evmasm" ("memory-safe") { .. }`
    fn assembly(&mut self) -> Bail<()> {
        self.pass()?;
        if self.kind(self.pos) == Some(Tok::Str) {
            (self.text_of(self.pos) == "\"evmasm\"")
                .then_some(())
                .ok_or(())?;
            self.pass()?;
        }
        if self.eat("(") {
            loop {
                (self.kind(self.pos) == Some(Tok::Str))
                    .then_some(())
                    .ok_or(())?;
                self.pass()?;
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        self.yul_block()
    }

    fn yul_block(&mut self) -> Bail<()> {
        self.expect("{")?;
        while !self.eat("}") {
            self.deeper(Self::yul_statement)?;
        }
        Ok(())
    }

    fn yul_name(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        (!word.is_empty() && !is_yul_word(word))
            .then_some(())
            .ok_or(())?;
        self.pass()
    }

    fn yul_names(&mut self) -> Bail<usize> {
        let mut count = 1;
        self.yul_name()?;
        while self.eat(",") {
            self.yul_name()?;
            count += 1;
        }
        Ok(count)
    }

    fn yul_statement(&mut self) -> Bail<()> {
        if self.at("{") {
            return self.yul_block();
        }
        // `=: x` of the instruction style takes the value from the stack.
        if self.at("=") && self.sign_at(self.pos + 1) == ":" {
            super::beyond_grammar();
            self.pass()?;
            self.pass()?;
            return self.yul_name();
        }
        match self.word_at(self.pos) {
            "let" => {
                self.pass()?;
                let count = self.yul_names()?;
                if self.eat(":=") {
                    return self.yul_value(count);
                }
                Ok(())
            }
            "if" => {
                self.pass()?;
                self.yul_expression()?;
                self.yul_block()
            }
            "for" => {
                self.pass()?;
                self.yul_block()?;
                self.yul_expression()?;
                self.yul_block()?;
                self.yul_block()
            }
            "switch" => {
                self.pass()?;
                self.yul_expression()?;
                let mut cases = 0;
                while self.eat_word("case") {
                    self.yul_literal().then_some(()).ok_or(())?;
                    self.yul_block()?;
                    cases += 1;
                }
                if self.eat_word("default") {
                    return self.yul_block();
                }
                (cases > 0).then_some(()).ok_or(())
            }
            "function" => {
                self.pass()?;
                self.yul_name()?;
                self.list(Self::yul_name)?;
                if self.eat("->") {
                    self.yul_names()?;
                }
                self.yul_block()
            }
            "leave" | "break" | "continue" => self.pass(),
            _ if self.sign_at(self.pos + 1) == ":" => {
                self.yul_name()?;
                self.pass()
            }
            _ => {
                let first = self.word_at(self.pos);
                self.yul_expression()?;
                let mut count = 1;
                let mut instruction = is_instruction(first);
                while self.eat(",") {
                    instruction |= is_instruction(self.word_at(self.pos));
                    self.yul_name()?;
                    while self.eat(".") {
                        self.yul_name()?;
                    }
                    count += 1;
                }
                if count == 1 && !self.at(":=") {
                    return Ok(());
                }
                // Behind a call or a literal there is nothing to assign to.
                let last = self
                    .pos
                    .checked_sub(1)
                    .map_or("", |last| self.word_at(last));
                (!last.is_empty() && !is_yul_word(last) && !first.is_empty())
                    .then_some(())
                    .ok_or(())?;
                // A variable of a version that does not know the instruction yet.
                if instruction {
                    super::beyond_grammar();
                }
                self.expect(":=")?;
                self.yul_value(count)
            }
        }
    }

    /// The value for this many variables; only a call gives several.
    fn yul_value(&mut self, count: usize) -> Bail<()> {
        self.yul_expression()?;
        let last = self
            .pos
            .checked_sub(1)
            .map_or("", |last| self.sign_at(last));
        (count == 1 || last == ")").then_some(()).ok_or(())
    }

    fn yul_literal(&mut self) -> bool {
        let text = self.text_of(self.pos);
        let read = match self.kind(self.pos) {
            Some(Tok::Number) => {
                let digits = text.bytes().all(|byte| byte.is_ascii_digit());
                text.starts_with("0x") && !text.contains('_')
                    || digits && (text == "0" || !text.starts_with('0'))
            }
            Some(Tok::Str) => true,
            Some(Tok::RawStr) => text.starts_with('h'),
            Some(Tok::Word) => matches!(text, "true" | "false"),
            _ => false,
        };
        read && self.pass().is_ok()
    }

    fn yul_expression(&mut self) -> Bail<()> {
        if self.yul_literal() {
            return Ok(());
        }
        let instruction = is_instruction(self.word_at(self.pos));
        self.yul_name()?;
        if self.at("(") {
            return self.deeper(|skim| skim.list(Self::yul_expression));
        }
        // `balance.slot` of a variable that has the name of an instruction.
        if self.at(".") && instruction {
            super::beyond_grammar();
        }
        while self.eat(".") {
            self.yul_name()?;
        }
        Ok(())
    }
}

// ---- facts ----

/// The places of the query `solidity.scm` in a tree.
fn places<'a>(tree: &Tree<'a>, path: &str) -> Places<'a> {
    let mut places = Places::default();
    for (index, node) in tree.nodes.iter().enumerate() {
        let Some(parent) = tree.parent(index) else {
            continue;
        };
        let around = tree.kind(parent);
        match node.kind {
            "identifier" => named_place(tree, index, parent, &mut places),
            "enum_value" => places.defs.push(RawDef {
                node: index,
                name: index,
                kind: SymKind::Const,
                text: tree.text(index),
                owner: None,
            }),
            "constructor" | "fallback" | "receive" if !node.named => places.defs.push(RawDef {
                node: parent,
                name: index,
                kind: SymKind::Fn,
                text: node.kind,
                owner: None,
            }),
            "string" if around == "import_directive" => places.imports.push(Import {
                spec: engine::unquote(tree.text(index)).into(),
                line: tree.nodes[parent].line,
                ..Import::default()
            }),
            _ => {}
        }
        if matches!(node.kind, "parameter" | "variable_declaration")
            && let Some(name) = tree.child(index, "name")
        {
            places.locals.push(name);
            let held = tree
                .child(index, "type")
                .filter(|&written| tree.child(written, "key_type").is_none())
                .and_then(|written| tree.child_of(written, "user_defined_type"))
                .and_then(|written| tree.kids(written).last());
            if let Some(&held) = held {
                places.bindings.push(RawTyped {
                    node: index,
                    name: tree.text(name),
                    type_name: engine::declared_type(path, tree.text(held as usize))
                        .unwrap_or_default(),
                });
            }
        }
        if matches!(node.kind, "state_variable_declaration" | "struct_member")
            && let (Some(name), Some(written)) =
                (tree.child(index, "name"), tree.child(index, "type"))
        {
            places.fields.push(RawTyped {
                node: index,
                name: tree.text(name),
                type_name: engine::field_type(path, tree.text(written)),
            });
        }
    }
    places
}

/// What a name declares or uses.
fn named_place<'a>(tree: &Tree<'a>, index: usize, parent: usize, places: &mut Places<'a>) {
    let field = tree.nodes[index].field;
    let text = tree.text(index);
    let defined = match tree.kind(parent) {
        _ if field != "name" => None,
        "contract_declaration" | "library_declaration" => Some(SymKind::Class),
        "interface_declaration" => Some(SymKind::Iface),
        "struct_declaration" => Some(SymKind::Struct),
        "enum_declaration" => Some(SymKind::Enum),
        "event_definition" | "error_declaration" | "user_defined_type_definition" => {
            Some(SymKind::Alias)
        }
        "constant_variable_declaration" => Some(SymKind::Const),
        "function_definition" | "modifier_definition" => Some(SymKind::Fn),
        "state_variable_declaration" => Some(SymKind::Var),
        _ => None,
    };
    if let Some(kind) = defined {
        places.defs.push(RawDef {
            node: parent,
            name: index,
            kind,
            text,
            owner: None,
        });
        return;
    }
    // The node around an expression, and the field that the expression fills there.
    let use_of = |expression: usize| {
        let field = tree.nodes[expression].field;
        (tree.parent_kind(expression), field)
    };
    let (kind, qualifier, arity) = match (tree.kind(parent), field) {
        ("expression", _) => match use_of(parent) {
            ("call_expression", "function")
            | ("emit_statement", "name")
            | ("revert_statement", "error") => (RefKind::Call, None, NO_ARITY),
            _ if text != "_" => (RefKind::Value, None, NO_ARITY),
            _ => return,
        },
        ("member_expression", "object")
            if text.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_' || ch == '$') =>
        {
            (RefKind::Value, None, NO_ARITY)
        }
        // `revert(Denied.selector)` names an error or an event.
        ("member_expression", "object")
            if text.starts_with(|ch: char| ch.is_ascii_uppercase())
                && tree
                    .child(parent, "property")
                    .is_some_and(|property| tree.text(property) == "selector") =>
        {
            (RefKind::Type, None, NO_ARITY)
        }
        ("member_expression", "property")
            if tree
                .parent(parent)
                .is_some_and(|around| use_of(around) == ("call_expression", "function")) =>
        {
            let object = tree.child(parent, "object").map(|object| tree.text(object));
            (RefKind::Call, object, NO_ARITY)
        }
        ("modifier_invocation", _) => (RefKind::Call, None, NO_ARITY),
        ("user_defined_type", _) if tree.nodes[parent].field == "ancestor" => {
            (RefKind::Inherit, None, 0)
        }
        ("user_defined_type", _) => (RefKind::Type, None, NO_ARITY),
        _ => return,
    };
    places.refs.push(RawRef {
        kind,
        node: index,
        name: text,
        qualifier,
        arity,
    });
}

#[cfg(all(test, feature = "lang-solidity"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives a Solidity file.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Solidity, path, Some(source))
                .expect("Solidity pack");
        let post_parse: [engine::PostParse; 2] = [
            crate::extract::solidity_types::post_parse,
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

    fn read(path: &str, source: &[u8]) -> Option<Parsed> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Solidity, path, Some(source))
                .expect("Solidity pack");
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
        ("empty.sol", ""),
        (
            "file.sol",
            "// Sells rows.\npragma solidity >=0.5.0 <0.9.0;\nimport \"./A.sol\";\nimport \"b.sol\" as B;\nimport * as C from 'c.sol';\nimport {D, E as F} from \"d.sol\";\nuint constant LIMIT = 3;\ntype Id is uint256;\nerror Gone(uint id, Id);\nfunction sum(uint a) pure returns (uint b) { b = a + LIMIT; }\n",
        ),
        (
            "contract.sol",
            "/// Keeps rows.\nabstract contract Store is Base(1), Lib.Other {\n  /// Opened. Once.\n  event Open(address indexed who, uint) anonymous;\n  /* All rows */ mapping(uint id => Row[]) private rows; // of all\n  // Not above.\n\n  uint public constant override MAX = 5;\n  address payable immutable owner;\n}\ninterface I { function f() external; }\nlibrary L {}\n",
        ),
        (
            "types.sol",
            "contract T {\n  struct Row { uint a; Lib.B[2][] b; function(uint) external returns (bool) c; }\n  enum Kind { One, Two }\n  function(Row memory) internal view f;\n  using {add as +, L.sub} for Id global;\n  using L for *;\n  bytes32 transient x;\n}\n",
        ),
        (
            "functions.sol",
            "contract A {\n  constructor(uint a) Base(a) payable { x = a; }\n  modifier only(uint a) virtual { require(a > 0); _; }\n  function f(Row calldata r, uint[] memory) public only(1) L.m virtual override(B, C.D) returns (uint n, Row memory) { return (r.a, r); }\n  receive() external payable {}\n  fallback(bytes calldata b) external returns (bytes memory) {}\n}\n",
        ),
        (
            "statements.sol",
            "contract A { function f() public {\n  if (a) b(); else if (c) { d = 1; } else return;\n  for (uint i = 0; i < 3; ++i) continue;\n  for (;;) { break; }\n  while (a) unchecked { i++; }\n  do { x -= 1; } while (x > 0);\n  emit Open(msg.sender, 1);\n  emit L.Open({who: a});\n  revert Gone(1);\n} }\n",
        ),
        (
            "declarations.sol",
            "contract A { function f() public {\n  (uint a, , Row memory r) = g();\n  (x, y) = (y, x);\n  Lib.Row[] storage s = rows;\n  uint8[3] memory t;\n  address payable p = payable(q);\n  r.load(a);\n  s[0].x = t;\n} }\n",
        ),
        (
            "reverts.sol",
            "contract A { function f() public {\n  revert();\n  revert(\"no\");\n  revert L.Gone({id: 1});\n  try this.f{gas: 1}() returns (uint a) { a; } catch Error(string memory why) { why; } catch (bytes memory) {} catch {}\n} }\n",
        ),
        (
            "expressions.sol",
            "contract A { uint x = (a + b) * c ** 2 - d / 3 % 4;\n  bool y = a && b || c == d != e;\n  uint z = a & b | c ^ d << 2 >> 1;\n  bool w = a <= b && c >= d;\n  uint v = a ? b : c + 1;\n}\n",
        ),
        (
            "operands.sol",
            "contract A { function f() public {\n  x = -a + ~b; delete rows; --a; b--;\n  c = !d(1); e = f[1][2]; g[1:]; h[:2]; i[:];\n  j = [uint(1), 2]; k = type(uint).max;\n  new Row[](3); new L.B{salt: s}(1);\n} }\n",
        ),
        (
            "chains.sol",
            "contract A { function f() public {\n  a.b.c(1).d{value: 2, gas: 3}(4)[5].e();\n  super.f(); this.g.selector;\n  abi.decode(x, (uint, L.B[], address payable));\n  payable(a).send(1); address(b).code; string.concat(s, t);\n  f(1)(2); g({a: 1, b: h}); run(back, L.step);\n} }\n",
        ),
        (
            "literals.sol",
            "contract A { uint a = 1_000 gwei; uint b = .5 ether; uint c = 2e10; uint d = 0xfF_00;\n  bytes e = hex\"00_ff\" hex'aa'; string f = \"a\\n\\x41\\u0041\" 'b\\'';\n  string g = unicode\"\u{e9}\"; bool h = true;\n}\n",
        ),
        (
            "assembly.sol",
            "contract A { function f() public { assembly (\"memory-safe\") {\n  let a := mload(0x40) let b, c := g(1)\n  a := add(b, 2) x.slot := c\n  if lt(a, b) { leave }\n  for { let i := 0 } lt(i, 3) { i := add(i, 1) } { break }\n  switch a case 0 { pop(gas) } default {}\n  function g(p) -> q, r { q := p }\n} } }\n",
        ),
        (
            "old.sol",
            "contract A { function () payable { }\n  function f() returns (uint) { var x = 1; var (a, b) = g(); return a; }\n  function () external g;\n  byte b;\n}\n",
        ),
        (
            "shadows.sol",
            "contract A { uint count; function f(Row memory row) internal {\n  mapping(Id => uint) storage held = all;\n  uint count = 1; run(count); row.count(count); count();\n} function g() private { run(count, row); } }\n",
        ),
        (
            "Store.t.sol",
            "contract StoreTest { /** @notice Opens. */ function testOpen() public { db.query(\"SELECT id FROM rows\"); } }\n",
        ),
        (
            "comments.sol",
            "contract /* a */ A { // b\n  function f(/* c */) /* d */ public { g(/* e */); /* f */ } // h\n  /* i */\n}\n",
        ),
        (
            "tight.sol",
            "contract A { function f() public {\n  x = !row.owner.active() || rows[1].load(2) == 3;\n  y = a ? b : c.d.e(1); z = a ? b : c ? d : e; w = -a[1].f(2) * 3;\n} function g() constant { throw; } }\n",
        ),
    ];

    const GIVEN_UP: &[&str] = &[
        "contract A {",
        "contract A { uint }",
        "contract A { function f( { } }",
        "contract A { function f() { a = ; } }",
        "contract A { function f() { a b c; } }",
        "contract A { function f() { a + ; } }",
        "contract A { function f() { a.(1); } }",
        "contract A { function f() { if a {} } }",
        "contract A { function f() { x = \"a\n\"; } }",
        "contract A { function f() { x = \"\\q\"; } }",
        "contract A { function f() { assembly { let } } }",
        "contract A { function f() { assembly { 1 := 2 } } }",
        "contract A { uint a = 1x; }",
        "/* open",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in GIVEN_UP {
            if check("a.sol", source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=<.,:-", check)
    }

    /// The calls of a source with their receivers: `row.owner.active`.
    fn calls(source: &str) -> Result<Vec<String>, String> {
        let parsed =
            read("a.sol", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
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

    /// Forms that the grammar rejects still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for source in [
            "pragma solidity ^0.8.x; contract A is B { uint a = load(); }",
            "contract A { uint a = +load(); }",
            "contract A { string a = unicode\"\\n\"; uint b = load(); }",
            "contract A { uint transient; uint a = load(); }",
            "contract A { function f() { unchecked = load(); } }",
            "contract A { function f() { emit = load(); } }",
            "contract A { function f() { uint type = 1; type = load(); } }",
            "contract A { function f() { assembly { a.slot := balance.slot =: b } load(); } }",
            "contract A { function f() { assembly { basefee := 1 } load(); } }",
        ] {
            if calls(source)? != ["load"] {
                return Err(format!("{source}: {:?}", calls(source)?));
            }
        }
        Ok(())
    }

    /// The receiver of a call starts behind the operators in front of it.
    #[test]
    fn operators_are_no_part_of_a_receiver() -> Result<(), String> {
        for (expression, expected) in [
            ("!row.owner.active()", "row.owner.active"),
            ("a || rows[1].load(2)", "rows[1].load"),
            ("a + b.c.load(1) * 2", "b.c.load"),
            ("a ? b : c.d.load()", "c.d.load"),
        ] {
            let source = format!("contract A {{ function f() constant {{ x = {expression}; }} }}");
            if calls(&source)? != [expected] {
                return Err(format!("{expression}: {:?}", calls(&source)?));
            }
        }
        Ok(())
    }

    /// Solidity files of the repository's fixtures.
    #[test]
    fn repository_fixtures_match_engine() -> Result<(), String> {
        let mut pending = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")];
        let mut files: Vec<PathBuf> = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|extension| extension == "sol") {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err("no Solidity fixtures".to_owned());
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

    /// `READER_PROBE_ROOT=DIR cargo test --bins -- --ignored --nocapture solidity::differential_oracle::probe`
    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        probe("sol", check);
    }
}
