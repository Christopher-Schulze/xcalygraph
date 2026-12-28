//! Fortran reader for free form (90 to 2023) and fixed form (77): statement by statement over the
//! tokens of `fortran_tokens` into the tree of `tree`, with the facts of the tree-sitter engine
//! (`queries/fortran.scm` and the reads of `tree_reads`), or `None` for the engine.
//!
//! No word is reserved: `if (a) = 1` assigns, so a statement is judged by its form first. Blocks of
//! statements leave no nodes, since no fact hangs on them; the reader only checks that they close.
//! Conditions of the preprocessor are nodes, like in the grammar. Where their branches do not fit
//! together, the reader takes the first one.

use super::fortran_tokens::{self, Form};
use super::lexer::{Tok, Token};
use super::tree::{self, Builder, Mark, Places, RawDef, RawRef, Tokens, Tree};
use crate::domain::facts::{Import, NO_ARITY, RefKind, SymKind};
use crate::domain::hash::FastMap;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Hooks, Parsed};

type Bail<T> = Result<T, ()>;

/// Extracts Fortran facts without tree-sitter, or returns `None` for the engine path.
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
    let lower = text.to_ascii_lowercase();
    // Some files with an ending of fixed form are written in free form.
    let forms: &[Form] = if is_fixed(path) {
        &[Form::Fixed, Form::Wide, Form::Free]
    } else {
        &[Form::Free]
    };
    forms.iter().find_map(|&form| {
        super::reader_starts();
        let tokens = fortran_tokens::tokens(source, form);
        if let Some(bad) = tokens.toks.last().filter(|token| token.bad) {
            super::given_up(bad.start);
            return None;
        }
        let whole = read(text, &lower, &tokens);
        let fitting;
        let tree = match whole.tree {
            Some(tree) => tree,
            None => {
                fitting = fitting_tokens(text, &lower, &tokens, whole.stop)?;
                read(text, &lower, &fitting).tree?
            }
        };
        let mut parsed = tree::assemble(&tree, path, hooks, places(&tree));
        read_constants(&tree, &mut parsed);
        if capture_sql {
            crate::extract::sql::embedded_outside(text, tokens.comments(), &mut parsed.facts);
        }
        Some(parsed)
    })
}

/// `.f`, `.for`, `.ftn` and `.f77` hold fixed form.
fn is_fixed(path: &str) -> bool {
    let ending = path.rsplit('.').next().unwrap_or_default();
    ["f", "for", "ftn", "f77"]
        .iter()
        .any(|fixed| ending.eq_ignore_ascii_case(fixed))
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
        pos: 0,
        build: Builder::new(text, tokens),
        blocks: Vec::new(),
        executing: false,
        preprocessed: tokens.toks.iter().any(|token| token.kind == Tok::RawStr),
        depth: 0,
    };
    if skim.file().is_err() {
        let stop = skim.tok(skim.pos).map_or(u32::MAX, |token| token.start);
        super::given_up(stop);
        return Attempt { tree: None, stop };
    }
    Attempt {
        tree: Some(skim.build.finish("translation_unit")),
        stop: u32::MAX,
    }
}

/// The tokens without the branches that do not fit together.
fn fitting_tokens(text: &str, lower: &str, tokens: &Tokens, stop: u32) -> Option<Tokens> {
    let known = fortran_tokens::conditions(text, tokens);
    tree::fit(tokens, &known, stop, |fewer| {
        let attempt = read(text, lower, fewer);
        attempt.tree.is_none().then_some(attempt.stop)
    })
}

/// An open block of statements.
#[derive(Clone, Copy)]
struct Block {
    /// The word behind its `end`.
    word: &'static str,
    /// The label of the statement that closes a loop, or 0.
    label: u32,
    /// It has a name, which its other words may repeat.
    named: bool,
    /// The last branch of a condition, or the first one of a selection, has begun.
    turned: bool,
}

/// Where statements stand.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    File,
    /// `module`, `submodule` and `block data` hold declarations only.
    Module,
    Procedure,
    Interface,
    Type,
    /// Behind `contains` of a type.
    Bindings,
    /// Behind `contains` of a module or a procedure.
    Contained,
}

struct Skim<'a> {
    /// The text in small letters, at the same places.
    lower: &'a str,
    toks: &'a [Token],
    pos: usize,
    build: Builder<'a>,
    blocks: Vec<Block>,
    /// The first statement that is no declaration has been read.
    executing: bool,
    /// The file has lines of the preprocessor, so words may be macros.
    preprocessed: bool,
    depth: usize,
}

/// The operators and values between points.
const DOTTED: [&str; 13] = [
    ".and.", ".or.", ".not.", ".eqv.", ".neqv.", ".eq.", ".ne.", ".lt.", ".le.", ".gt.", ".ge.",
    ".true.", ".false.",
];

const MAX_DEPTH: usize = 200;

/// `external`, `target` and the other attributes that are statements, too.
fn is_attribute(word: &str) -> bool {
    matches!(
        word,
        "allocatable"
            | "asynchronous"
            | "automatic"
            | "codimension"
            | "contiguous"
            | "device"
            | "dimension"
            | "external"
            | "intent"
            | "intrinsic"
            | "managed"
            | "optional"
            | "pinned"
            | "pointer"
            | "protected"
            | "static"
            | "target"
            | "texture"
            | "value"
            | "volatile"
    )
}

fn is_prefix(word: &str) -> bool {
    matches!(
        word,
        "elemental" | "impure" | "module" | "non_recursive" | "pure" | "recursive" | "simple"
    )
}

fn is_intrinsic_type(word: &str) -> bool {
    matches!(
        word,
        "byte"
            | "character"
            | "complex"
            | "double"
            | "doublecomplex"
            | "doubleprecision"
            | "integer"
            | "logical"
            | "real"
    )
}

/// Words that the grammar takes for no name where a statement or a declared name starts.
fn only_leads(word: &str) -> bool {
    matches!(
        word,
        "abstract"
            | "allocate"
            | "assign"
            | "associate"
            | "backspace"
            | "bind"
            | "case"
            | "character"
            | "class"
            | "close"
            | "codimension"
            | "common"
            | "complex"
            | "contains"
            | "continue"
            | "deallocate"
            | "doublecomplex"
            | "doubleprecision"
            | "elemental"
            | "elsewhere"
            | "endfile"
            | "enum"
            | "enumeration"
            | "equivalence"
            | "forall"
            | "function"
            | "goto"
            | "implicit"
            | "import"
            | "impure"
            | "integer"
            | "intent"
            | "interface"
            | "logical"
            | "namelist"
            | "notify"
            | "nullify"
            | "pause"
            | "print"
            | "procedure"
            | "protected"
            | "pure"
            | "read"
            | "recursive"
            | "return"
            | "rewind"
            | "selectcase"
            | "selectrank"
            | "selecttype"
            | "simple"
            | "subroutine"
            | "typeof"
            | "use"
            | "volatile"
            | "write"
    ) || word.strip_prefix("end").is_some_and(|unit| {
        matches!(
            unit,
            "associate"
                | "block"
                | "blockdata"
                | "critical"
                | "do"
                | "enum"
                | "enumeration"
                | "forall"
                | "function"
                | "interface"
                | "module"
                | "procedure"
                | "program"
                | "select"
                | "submodule"
                | "subroutine"
                | "team"
                | "type"
                | "where"
        )
    })
}

/// `.and.`, `==`, `//`: a sign between two operands.
fn is_operator(sign: &str) -> bool {
    matches!(
        sign,
        "+" | "-" | "*" | "/" | "**" | "//" | "==" | "/=" | "<" | "<=" | ">" | ">="
    ) || sign.len() > 2
        && sign.starts_with('.')
        && !matches!(sign, ".true." | ".false." | ".not." | ".nil.")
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
        let sign = self.written_sign(index);
        if !sign.starts_with('.') || !sign.contains([' ', '\t']) {
            return sign;
        }
        // `. AND.` of fixed form
        DOTTED
            .into_iter()
            .find(|dotted| {
                let mut letters = sign.chars().filter(|letter| !letter.is_whitespace());
                dotted.chars().all(|letter| letters.next() == Some(letter))
                    && letters.next().is_none()
            })
            .unwrap_or(sign)
    }

    fn written_sign(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Tok::Punct) {
            self.text_of(index)
        } else {
            ""
        }
    }

    /// The word of the preprocessor line at this place, or nothing.
    fn directive_at(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Tok::RawStr) {
            fortran_tokens::directive_word(self.text_of(index))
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

    /// The statement ends here.
    fn at_end(&self, index: usize) -> bool {
        matches!(self.kind(index), None | Some(Tok::Rune))
    }

    /// Two tokens without anything between them.
    fn touches(&self, index: usize) -> bool {
        match (self.tok(index), self.tok(index + 1)) {
            (Some(one), Some(other)) => one.end == other.start,
            _ => false,
        }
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

    fn mark(&mut self) -> Bail<Mark> {
        let token = self.tok(self.pos).ok_or(())?;
        Ok(self.build.mark(token))
    }

    /// Takes a name; every word is one.
    fn name(&mut self, kind: &'static str, field: &'static str) -> Bail<()> {
        (self.kind(self.pos) == Some(Tok::Word))
            .then_some(())
            .ok_or(())?;
        self.leaf(kind, field)
    }

    fn end_statement(&mut self) -> Bail<()> {
        (self.kind(self.pos) == Some(Tok::Rune))
            .then_some(())
            .ok_or(())?;
        self.pass()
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

    /// The place behind the bracket that opens here.
    fn behind_bracket(&self, from: usize) -> usize {
        let mut depth = 0_usize;
        let mut at = from;
        while !self.at_end(at) {
            match self.sign_at(at) {
                "(" | "(/" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                _ => {}
            }
            at += 1;
            if depth == 0 {
                break;
            }
        }
        at
    }

    /// `one, two` with this between them.
    fn list(&mut self, mut part: impl FnMut(&mut Self) -> Bail<()>) -> Bail<()> {
        loop {
            // `run(a, #include "arguments.inc" )` takes parts of the list from another file.
            if self.directive_at(self.pos) == "include" {
                super::beyond_grammar();
                self.pass()?;
            } else {
                part(self)?;
            }
            if !self.eat(",") {
                return Ok(());
            }
        }
    }
}

// ---- units ----

impl<'a> Skim<'a> {
    fn file(&mut self) -> Bail<()> {
        self.items(Place::File)?;
        (self.pos == self.toks.len()).then_some(()).ok_or(())
    }

    /// Everything that may stand at this place, up to the word or the line that ends it.
    fn items(&mut self, place: Place) -> Bail<()> {
        while self.pos < self.toks.len() {
            match self.directive_at(self.pos) {
                "" => {}
                "if" | "ifdef" | "ifndef" => {
                    self.deeper(|skim| skim.condition(place))?;
                    continue;
                }
                "else" | "elif" | "elifdef" | "elifndef" | "endif" => return Ok(()),
                _ => {
                    self.directive()?;
                    continue;
                }
            }
            if self.kind(self.pos) == Some(Tok::Rune) {
                self.pass()?;
                continue;
            }
            if place != Place::File && self.at_unit_end() {
                return Ok(());
            }
            match place {
                Place::File => self.unit()?,
                Place::Module | Place::Procedure => {
                    if self.at_word("contains") && self.at_end(self.pos + 1) {
                        self.contained(Place::Contained)?;
                    } else {
                        self.statement(place)?;
                    }
                }
                Place::Interface => self.interface_item()?,
                Place::Type => {
                    if self.at_word("contains") && self.at_end(self.pos + 1) {
                        self.contained(Place::Bindings)?;
                    } else {
                        self.component()?;
                    }
                }
                Place::Bindings => self.bound()?,
                Place::Contained => {
                    if self.at_word("include") {
                        self.include()?;
                        self.end_statement()?;
                    } else {
                        self.procedure()?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `contains` and what follows it.
    fn contained(&mut self, place: Place) -> Bail<()> {
        let mark = self.mark()?;
        self.leaf("contains_statement", "")?;
        if place == Place::Bindings {
            self.end_binding()?;
        } else {
            self.end_statement()?;
        }
        self.items(place)?;
        self.build.close(
            mark,
            if place == Place::Bindings {
                "derived_type_procedures"
            } else {
                "internal_procedures"
            },
        );
        Ok(())
    }

    /// `end`, `end module m`, `endsubroutine`: the end of a unit, not of a block of statements.
    fn at_unit_end(&self) -> bool {
        let word = self.word_at(self.pos);
        let unit = |word: &str| {
            matches!(
                word,
                "block"
                    | "blockdata"
                    | "enum"
                    | "function"
                    | "interface"
                    | "module"
                    | "procedure"
                    | "program"
                    | "submodule"
                    | "subroutine"
                    | "type"
            )
        };
        if word == "end" {
            let next = self.word_at(self.pos + 1);
            // `end block` ends a block of statements, `end block data` a unit.
            return self.at_end(self.pos + 1)
                || unit(next) && (next != "block" || self.word_at(self.pos + 2) == "data");
        }
        let joined = word.strip_prefix("end").is_some_and(unit);
        joined && word != "endblock" && !self.assigns() && self.sign_at(self.pos + 1) != "("
    }

    /// The end of a unit, with its name.
    fn unit_end(&mut self, unit: &str) -> Bail<()> {
        self.blocks.is_empty().then_some(()).ok_or(())?;
        let word = self.word_at(self.pos);
        self.leaf("end_statement", "")?;
        if word == "end" {
            if !self.at_end(self.pos) {
                self.expect_word(unit)?;
                if unit == "block" {
                    self.expect_word("data")?;
                }
            }
        } else {
            let joined = word.strip_prefix("end").unwrap_or_default();
            (joined == unit || unit == "block" && joined == "blockdata")
                .then_some(())
                .ok_or(())?;
        }
        if self.kind(self.pos) == Some(Tok::Word) {
            self.name("name", "")?;
        }
        self.end_statement()
    }

    /// A label in front of the `end` of a unit.
    fn end_label(&mut self) -> Bail<()> {
        if self.kind(self.pos) == Some(Tok::Number) {
            self.pass()?;
        }
        Ok(())
    }

    fn unit(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        let next = self.word_at(self.pos + 1);
        let named = !next.is_empty() && self.at_end(self.pos + 2);
        let head = self.procedure_head();
        if self.assigns() {
            return self.main_program();
        }
        match word {
            "module" if named && head.is_none() => {
                let mark = self.mark()?;
                self.pass()?;
                self.titled(mark, "module_statement")?;
                self.scope(Place::Module, "module")?;
                self.build.close(mark, "module");
                Ok(())
            }
            "submodule" if self.sign_at(self.pos + 1) == "(" => {
                let mark = self.mark()?;
                self.pass()?;
                self.pass()?;
                self.name("module_name", "")?;
                if self.eat(":") {
                    self.name("module_name", "")?;
                }
                self.expect(")")?;
                self.titled(mark, "submodule_statement")?;
                self.scope(Place::Module, "submodule")?;
                self.build.close(mark, "submodule");
                Ok(())
            }
            "program" if named => {
                let mark = self.mark()?;
                self.pass()?;
                self.titled(mark, "program_statement")?;
                self.scope(Place::Procedure, "program")?;
                self.build.close(mark, "program");
                Ok(())
            }
            "block" | "blockdata" if word == "blockdata" || next == "data" => {
                let mark = self.mark()?;
                self.pass()?;
                if word == "block" {
                    self.pass()?;
                }
                if self.kind(self.pos) == Some(Tok::Word) {
                    self.name("name", "")?;
                }
                self.end_statement()?;
                self.scope(Place::Module, "block")?;
                self.build.close(mark, "block_data");
                Ok(())
            }
            "include" => {
                self.include()?;
                self.end_statement()
            }
            "interface" | "abstract" if self.opens_interface() => self.interface(),
            _ if head.is_some() => self.procedure(),
            _ => self.main_program(),
        }
    }

    /// The name of a unit and the end of the statement, which becomes a node.
    fn titled(&mut self, mark: Mark, kind: &'static str) -> Bail<()> {
        self.name("name", "name")?;
        self.end_statement()?;
        self.build.close(mark, kind);
        Ok(())
    }

    /// The statements of a unit up to its end.
    fn scope(&mut self, place: Place, unit: &str) -> Bail<()> {
        self.deeper(|skim| {
            let around = std::mem::replace(&mut skim.executing, false);
            let blocks = std::mem::take(&mut skim.blocks);
            skim.items(place)?;
            skim.end_label()?;
            skim.unit_end(unit)?;
            skim.blocks = blocks;
            skim.executing = around;
            Ok(())
        })
    }

    /// A program without a head, or the lines of a file that others include.
    fn main_program(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.executing = false;
        self.items(Place::Procedure)?;
        self.end_label()?;
        if self.pos == self.toks.len() {
            self.blocks.is_empty().then_some(()).ok_or(())?;
            super::beyond_grammar();
            self.build.close(mark, "included_lines");
            return Ok(());
        }
        self.unit_end("program")?;
        self.build.close(mark, "program");
        Ok(())
    }

    /// The place of `function` or `subroutine` in the head of a procedure that starts here.
    fn procedure_head(&self) -> Option<usize> {
        let mut at = self.pos;
        loop {
            let word = self.word_at(at);
            let next = self.sign_at(at + 1);
            match word {
                "function" | "subroutine" => {
                    let named = !self.word_at(at + 1).is_empty();
                    let ends = self.at_end(at + 2)
                        || self.sign_at(at + 2) == "("
                        || matches!(self.word_at(at + 2), "bind" | "result");
                    return (named && ends).then_some(at);
                }
                "procedure" => {
                    let module = at > self.pos && self.word_at(at - 1) == "module";
                    let named = !self.word_at(at + 1).is_empty() && self.at_end(at + 2);
                    return (module && named).then_some(at);
                }
                _ if is_prefix(word) => at += 1,
                "attributes" if next == "(" => at = self.behind_bracket(at + 1),
                "type" | "class" if next == "(" => at = self.behind_bracket(at + 1),
                _ if is_intrinsic_type(word) => {
                    at += 1;
                    if word == "double" {
                        at += 1;
                    }
                    if self.sign_at(at) == "*" {
                        at += 1;
                        at = if self.sign_at(at) == "(" {
                            self.behind_bracket(at)
                        } else {
                            at + 1
                        };
                    } else if self.sign_at(at) == "(" {
                        at = self.behind_bracket(at);
                    }
                }
                _ => return None,
            }
        }
    }

    /// A function, a subroutine or a module procedure with its body.
    fn procedure(&mut self) -> Bail<()> {
        let head = self.procedure_head().ok_or(())?;
        let mark = self.mark()?;
        while self.pos < head {
            let word = self.word_at(self.pos);
            if is_intrinsic_type(word) || matches!(word, "type" | "class") {
                self.a_type("type")?;
            } else if word == "attributes" {
                super::beyond_grammar();
                while self.pos < head && !is_prefix(self.word_at(self.pos)) {
                    self.pass()?;
                }
            } else {
                if word == "non_recursive" {
                    super::beyond_grammar();
                }
                self.leaf("procedure_qualifier", "")?;
            }
        }
        let word = self.word_at(self.pos);
        self.pass()?;
        self.name("name", "name")?;
        if self.at("(") {
            self.parameters()?;
        }
        while !self.at_end(self.pos) {
            match self.word_at(self.pos) {
                "bind" => self.binding_to_c()?,
                "result" if word == "function" => {
                    let result = self.mark()?;
                    self.pass()?;
                    self.expect("(")?;
                    self.name("identifier", "")?;
                    self.expect(")")?;
                    self.build.close(result, "function_result");
                }
                _ => return Err(()),
            }
        }
        self.end_statement()?;
        let (statement, whole) = match word {
            "function" => ("function_statement", "function"),
            "subroutine" => ("subroutine_statement", "subroutine"),
            _ => ("module_procedure_statement", "module_procedure"),
        };
        self.build.close(mark, statement);
        self.scope(Place::Procedure, word)?;
        self.build.close(mark, whole);
        Ok(())
    }

    /// `(a, b, *)`
    fn parameters(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        if self.eat(")") {
            return Ok(());
        }
        self.list(|skim| {
            if skim.at("*") {
                super::beyond_grammar();
                return skim.pass();
            }
            skim.name("identifier", "")
        })?;
        self.expect(")")?;
        self.build.close(mark, "parameters");
        self.build.field("parameters");
        Ok(())
    }

    /// `bind(c, name = 'run')`
    fn binding_to_c(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        self.expect("(")?;
        self.name("identifier", "")?;
        if self.eat(",") {
            (self.sign_at(self.pos + 1) == "=")
                .then_some(())
                .ok_or(())?;
            self.argument()?;
        }
        self.expect(")")?;
        self.build.close(mark, "language_binding");
        Ok(())
    }
}

// ---- preprocessor ----

impl<'a> Skim<'a> {
    /// A line that decides nothing: `#define A 1`, `#include "a.h"`.
    fn directive(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.directive_at(self.pos);
        self.directive_names(word)?;
        self.build.close(
            mark,
            match word {
                "define" => "preproc_def",
                "include" => "preproc_include",
                _ => "preproc_call",
            },
        );
        Ok(())
    }

    /// Takes a line of the preprocessor with the names that the grammar sees in it.
    fn directive_names(&mut self, word: &str) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        let line = self.text_of(self.pos);
        fortran_tokens::is_directive(line).then_some(()).ok_or(())?;
        let start = token.start as usize;
        let behind = line.find(word).map_or(line.len(), |at| at + word.len());
        let every = matches!(word, "if" | "elif");
        let single = matches!(word, "ifdef" | "ifndef" | "elifdef" | "elifndef" | "define");
        let mut at = behind;
        // Other directives name nothing.
        let named = if every || single { line } else { "" };
        loop {
            let rest = named.get(at..).unwrap_or_default();
            let Some(gap) = rest.find(|ch: char| ch.is_ascii_alphabetic() || ch == '_') else {
                break;
            };
            // Text and numbers in a condition hold no names.
            if rest[..gap].contains(['"', '\'']) || rest[..gap].contains("/*") {
                break;
            }
            let from = at + gap;
            let numeric = line[..from].ends_with(|ch: char| ch.is_ascii_digit());
            let length = line[from..]
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .unwrap_or(line.len() - from);
            at = from + length;
            if numeric || &line[from..at] == "defined" {
                continue;
            }
            // The grammar makes a call of a macro in a condition.
            if every && line[at..].trim_start().starts_with('(') {
                super::beyond_grammar();
            }
            let name = Token {
                start: (start + from) as u32,
                end: (start + at) as u32,
                ..*token
            };
            self.build.leaf(&name, "identifier", true);
            self.build.field("name");
            if single {
                break;
            }
        }
        self.pass()
    }

    /// `#ifdef A` with everything up to its `#endif`.
    fn condition(&mut self, place: Place) -> Bail<()> {
        let mut open: Vec<(Mark, &'static str)> = Vec::new();
        let executing = self.executing;
        let mut executed = false;
        loop {
            let word = self.directive_at(self.pos);
            let kind = match word {
                "if" => "preproc_if",
                "ifdef" | "ifndef" => "preproc_ifdef",
                "elif" => "preproc_elif",
                "elifdef" | "elifndef" => "preproc_elifdef",
                "else" => "preproc_else",
                "endif" => break,
                _ => return Err(()),
            };
            open.push((self.mark()?, kind));
            self.directive_names(word)?;
            let blocks = self.blocks.len();
            self.executing = executing;
            self.items(place)?;
            executed |= self.executing;
            // A branch closes what it opens.
            (self.blocks.len() == blocks && !self.directive_at(self.pos).is_empty())
                .then_some(())
                .ok_or(())?;
        }
        self.executing = executed;
        while let Some((mark, kind)) = open.pop() {
            if open.is_empty() {
                self.directive_names("endif")?;
            }
            self.build.close(mark, kind);
        }
        Ok(())
    }
}

// ---- interfaces and types ----

impl<'a> Skim<'a> {
    fn opens_interface(&self) -> bool {
        let at = self.pos + usize::from(self.at_word("abstract"));
        self.word_at(at) == "interface" && (self.at_end(at + 1) || !self.word_at(at + 1).is_empty())
    }

    /// `operator(+)`, `assignment(=)`, `read(formatted)`: false where none stands.
    fn generic_procedure(&mut self) -> Bail<bool> {
        let word = self.word_at(self.pos);
        if !matches!(word, "operator" | "assignment" | "read" | "write")
            || !matches!(self.sign_at(self.pos + 1), "(" | "(/")
        {
            return Ok(false);
        }
        let mark = self.mark()?;
        self.pass()?;
        let behind = self.behind_bracket(self.pos);
        let known = match word {
            "assignment" => self.sign_at(self.pos + 1) == "=",
            "operator" => true,
            _ => matches!(self.word_at(self.pos + 1), "formatted" | "unformatted"),
        };
        (known && behind == self.pos + 3 || self.at("(/"))
            .then_some(())
            .ok_or(())?;
        while !self.eat(")") {
            self.pass()?;
        }
        self.build.close(mark, "generic_procedure");
        Ok(true)
    }

    /// `interface to_text .. end interface`
    fn interface(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.at_word("abstract") {
            self.leaf("abstract_specifier", "")?;
        }
        self.expect_word("interface")?;
        if !self.at_end(self.pos) && !self.generic_procedure()? {
            self.name("name", "name")?;
        }
        // The grammar waits for the bracket behind these words.
        let last = self
            .pos
            .checked_sub(1)
            .map_or("", |last| self.word_at(last));
        if matches!(last, "operator" | "assignment" | "read" | "write") {
            super::beyond_grammar();
        }
        self.end_statement()?;
        self.build.close(mark, "interface_statement");
        self.items(Place::Interface)?;
        let word = self.word_at(self.pos);
        self.leaf("end_statement", "")?;
        if word == "end" {
            if !self.at_end(self.pos) {
                self.expect_word("interface")?;
            }
        } else {
            (word == "endinterface").then_some(()).ok_or(())?;
        }
        if !self.at_end(self.pos) && !self.generic_procedure()? {
            self.name("name", "")?;
        }
        self.end_statement()?;
        self.build.close(mark, "interface");
        Ok(())
    }

    fn interface_item(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        let next = self.word_at(self.pos + 1);
        if word == "import" {
            self.import()?;
            return self.end_statement();
        }
        if word == "procedure" || word == "module" && next == "procedure" {
            let mark = self.mark()?;
            self.procedure_kind()?;
            self.eat("::");
            self.list(|skim| skim.method_name("declarator"))?;
            self.end_statement()?;
            self.build.close(mark, "procedure_statement");
            return Ok(());
        }
        if word == "include" {
            self.include()?;
            return self.end_statement();
        }
        self.procedure()
    }

    fn procedure_kind(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.eat_word("module");
        self.expect_word("procedure")?;
        self.build.close(mark, "procedure_kind");
        Ok(())
    }

    /// `type, extends(base) :: row .. end type`
    fn derived_type(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        while self.eat(",") {
            match self.word_at(self.pos) {
                "extends" => {
                    let base = self.mark()?;
                    self.pass()?;
                    self.expect("(")?;
                    self.name("identifier", "")?;
                    self.expect(")")?;
                    self.build.close(base, "base_type_specifier");
                }
                "public" | "private" => self.leaf("access_specifier", "")?,
                "abstract" => self.leaf("abstract_specifier", "")?,
                "bind" => self.binding_to_c()?,
                _ => return Err(()),
            }
        }
        self.eat("::");
        self.name("type_name", "")?;
        if self.at("(") {
            self.arguments("derived_type_parameter_list")?;
        }
        self.end_statement()?;
        self.build.close(mark, "derived_type_statement");
        self.items(Place::Type)?;
        self.unit_end_of("type")?;
        self.build.close(mark, "derived_type_definition");
        Ok(())
    }

    /// The end of a type or an enumeration, which stands between statements.
    fn unit_end_of(&mut self, unit: &str) -> Bail<()> {
        let blocks = std::mem::take(&mut self.blocks);
        self.unit_end(unit)?;
        self.blocks = blocks;
        Ok(())
    }

    /// A line of a type in front of `contains`.
    fn component(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        if matches!(word, "private" | "public" | "sequence") && self.at_end(self.pos + 1) {
            self.leaf("access_statement", "")?;
        } else if word == "include" {
            self.include()?;
        } else {
            self.starts_declaration().then_some(()).ok_or(())?;
            self.declaration()?;
        }
        self.end_statement()
    }

    /// The end of a line behind `contains`, where the grammar knows no semicolon.
    fn end_binding(&mut self) -> Bail<()> {
        if self.text_of(self.pos) == ";" {
            super::beyond_grammar();
        }
        self.end_statement()
    }

    /// A line of a type behind `contains`.
    fn bound(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        match self.word_at(self.pos) {
            "private" if self.at_end(self.pos + 1) => {
                self.leaf("private_statement", "")?;
                return self.end_binding();
            }
            "include" => {
                self.include()?;
                return self.end_binding();
            }
            "procedure" => {
                self.leaf("procedure_kind", "")?;
                if self.eat("(") {
                    self.name("procedure_interface", "")?;
                    self.expect(")")?;
                }
                while self.eat(",") {
                    self.procedure_attribute()?;
                }
                self.eat("::");
                self.list(|skim| {
                    if skim.sign_at(skim.pos + 1) != "=>" {
                        return skim.method_name("declarator");
                    }
                    let bound = skim.mark()?;
                    skim.binding_name()?;
                    skim.pass()?;
                    skim.method_name("")?;
                    skim.build.close(bound, "binding");
                    skim.build.field("declarator");
                    Ok(())
                })?;
                self.end_binding()?;
                self.build.close(mark, "procedure_statement");
            }
            "generic" => {
                self.pass()?;
                if self.eat(",") {
                    matches!(self.word_at(self.pos), "public" | "private")
                        .then_some(())
                        .ok_or(())?;
                    self.leaf("access_specifier", "")?;
                }
                self.expect("::")?;
                let bound = self.mark()?;
                self.binding_name()?;
                self.expect("=>")?;
                self.list(|skim| skim.method_name(""))?;
                self.build.close(bound, "binding_list");
                self.build.field("declarator");
                self.end_binding()?;
                self.build.close(mark, "generic_statement");
            }
            "final" => {
                self.pass()?;
                if !self.eat("::") {
                    super::beyond_grammar();
                }
                self.list(|skim| skim.method_name("declarator"))?;
                self.end_binding()?;
                self.build.close(mark, "final_statement");
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// The name of a procedure. A macro of the preprocessor may wrap it: `WRAP(load)`.
    fn method_name(&mut self, field: &'static str) -> Bail<()> {
        if self.sign_at(self.pos + 1) != "(" {
            return self.name("method_name", field);
        }
        self.preprocessed.then_some(()).ok_or(())?;
        super::beyond_grammar();
        self.pass()?;
        self.pass()?;
        self.name("method_name", field)?;
        self.expect(")")
    }

    fn binding_name(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if !self.generic_procedure()? {
            self.name("identifier", "")?;
        }
        self.build.close(mark, "binding_name");
        Ok(())
    }

    /// `pass(this)`, `deferred`, `nopass`
    fn procedure_attribute(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        matches!(
            word,
            "deferred" | "pass" | "nopass" | "non_overridable" | "public" | "private" | "pointer"
        )
        .then_some(())
        .ok_or(())?;
        self.pass()?;
        if word == "pass" && self.eat("(") {
            self.name("identifier", "")?;
            self.expect(")")?;
        }
        self.build.close(mark, "procedure_attribute");
        Ok(())
    }
}

// ---- declarations ----

impl<'a> Skim<'a> {
    /// `name(..)%part(..) =` starts here: an assignment, whatever word leads it.
    fn assigns(&self) -> bool {
        if self.kind(self.pos) != Some(Tok::Word) {
            return false;
        }
        let mut at = self.pos + 1;
        loop {
            match self.sign_at(at) {
                "(" | "(/" | "[" => at = self.behind_bracket(at),
                "%" if !self.word_at(at + 1).is_empty() => at += 2,
                "=" | "=>" => return true,
                _ => return false,
            }
        }
    }

    /// `integer`, `type(row)`, `procedure(run)`: a declaration of variables starts here.
    fn starts_declaration(&self) -> bool {
        let called = self.sign_at(self.pos + 1) == "(";
        match self.word_at(self.pos) {
            "type" | "class" | "procedure" | "typeof" | "classof" => called,
            word => is_intrinsic_type(word),
        }
    }

    /// `real(kind=rk)`, `character(len=*)`, `integer*8`, `type(row(4))`, `class(*)`
    fn a_type(&mut self, field: &'static str) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        let kind = if is_intrinsic_type(word) {
            self.pass()?;
            if word == "double" {
                matches!(self.word_at(self.pos), "precision" | "complex")
                    .then_some(())
                    .ok_or(())?;
                self.pass()?;
            }
            self.type_kind()?;
            "intrinsic_type"
        } else {
            matches!(word, "type" | "class").then_some(()).ok_or(())?;
            self.pass()?;
            self.expect("(")?;
            if !self.eat("*") {
                if is_intrinsic_type(self.word_at(self.pos)) {
                    self.a_type("name")?;
                } else {
                    self.name("type_name", "name")?;
                    self.type_kind()?;
                }
            }
            self.expect(")")?;
            "derived_type"
        };
        self.build.close(mark, kind);
        self.build.field(field);
        Ok(())
    }

    /// `(rk)`, `(len=5, kind=ck)`, `*8`, `*(*)`
    fn type_kind(&mut self) -> Bail<()> {
        if self.at("(") {
            return self.arguments("kind");
        }
        if !self.at("*") {
            return Ok(());
        }
        let mark = self.mark()?;
        self.pass()?;
        if self.kind(self.pos) == Some(Tok::Number) {
            self.whole_number()?;
        } else {
            self.expect("(")?;
            if self.at("*") {
                self.pass()?;
            } else {
                self.expression()?;
            }
            self.expect(")")?;
        }
        // `character*8, a`
        self.build.close(mark, "kind");
        Ok(())
    }

    /// `type, attribute :: a = 1, b(2) => null()`
    fn declaration(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        if word == "procedure" {
            let held = self.mark()?;
            self.pass()?;
            self.expect("(")?;
            if !self.at(")") {
                if is_intrinsic_type(self.word_at(self.pos))
                    || matches!(self.word_at(self.pos), "type" | "class")
                        && self.sign_at(self.pos + 1) == "("
                {
                    self.a_type("")?;
                } else {
                    self.name("procedure_interface", "")?;
                }
            }
            self.expect(")")?;
            self.build.close(held, "procedure");
            self.build.field("type");
        } else if matches!(word, "typeof" | "classof") {
            let held = self.mark()?;
            self.pass()?;
            self.expect("(")?;
            self.expression()?;
            self.expect(")")?;
            self.build.close(held, "declared_type");
            self.build.field("type");
        } else {
            self.a_type("type")?;
        }
        let mut attributes = 0;
        while self.eat(",") {
            // `character*8, a` is an old way to write a declaration.
            self.attribute()?;
            self.build.field("attribute");
            attributes += 1;
        }
        if !self.eat("::") && attributes > 0 {
            return Err(());
        }
        self.list(Self::declared)?;
        self.build.close(mark, "variable_declaration");
        Ok(())
    }

    fn attribute(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        if word == "bind" {
            return self.binding_to_c();
        }
        let pass = matches!(word, "pass" | "nopass" | "deferred");
        (is_attribute(word)
            || pass
            || matches!(
                word,
                "parameter" | "public" | "private" | "save" | "kind" | "len" | "rank" | "constant"
            ))
        .then_some(())
        .ok_or(())?;
        self.pass()?;
        if self.at("(") {
            if word == "intent" {
                self.pass()?;
                self.intent()?;
            } else {
                self.arguments("argument_list")?;
            }
        } else if self.at("[") {
            self.coindex()?;
        }
        self.build.close(
            mark,
            if pass {
                "procedure_attribute"
            } else {
                "type_qualifier"
            },
        );
        Ok(())
    }

    /// `in)`, `in out)`
    fn intent(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        matches!(word, "in" | "out" | "inout")
            .then_some(())
            .ok_or(())?;
        self.pass()?;
        if word == "in" {
            self.eat_word("out");
        }
        self.expect(")")
    }

    /// `a`, `a(2)*8`, `a[*]`: a name with its shape.
    fn declarator(&mut self, field: &'static str) -> Bail<()> {
        let mark = self.mark()?;
        if only_leads(self.word_at(self.pos)) {
            super::beyond_grammar();
        }
        self.name("identifier", field)?;
        let sized = self.at("(") || self.at("*");
        if sized {
            self.build.field("");
            if self.at("(") {
                self.arguments("size")?;
            }
            if self.at("*") {
                self.type_kind()?;
            }
            self.build.close(mark, "sized_declarator");
            self.build.field(field);
        }
        if self.at("[") {
            self.build.field("");
            self.coindex()?;
            self.build.close(mark, "coarray_declarator");
            self.build.field(field);
        }
        Ok(())
    }

    /// A declared name with its first value.
    fn declared(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.declarator("declarator")?;
        let kind = match self.sign_at(self.pos) {
            "=" => "init_declarator",
            "=>" => "pointer_init_declarator",
            "/" => "data_declarator",
            _ => return Ok(()),
        };
        self.build.field("left");
        if kind == "data_declarator" {
            self.data_value()?;
        } else {
            self.pass()?;
            self.expression()?;
        }
        self.build.field("right");
        self.build.close(mark, kind);
        self.build.field("declarator");
        Ok(())
    }

    /// `[2, *]`, `[:]`
    fn coindex(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expect("[")?;
        self.list(Self::argument)?;
        self.expect("]")?;
        self.build.close(mark, "coarray_size");
        Ok(())
    }

    /// `/1, 3*0.0, 'a'/`
    fn data_value(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expect("/")?;
        self.list(|skim| {
            let counted = !skim.at("+") && !skim.at("-");
            skim.constant()?;
            if counted && skim.eat("*") {
                skim.constant()?;
            }
            Ok(())
        })?;
        self.expect("/")?;
        self.build.close(mark, "data_value");
        Ok(())
    }

    fn constant(&mut self) -> Bail<()> {
        if self.at("+") || self.at("-") {
            self.pass()?;
        }
        self.operand()
    }

    /// A statement that declares, without its end; false for any other one.
    fn specification(&mut self) -> Bail<bool> {
        let word = self.word_at(self.pos);
        let next = self.sign_at(self.pos + 1);
        if self.starts_declaration() {
            self.declaration()?;
            return Ok(true);
        }
        let mark = self.mark()?;
        let kind = match word {
            "use" => {
                self.pass()?;
                if self.eat(",") {
                    matches!(self.word_at(self.pos), "intrinsic" | "non_intrinsic")
                        .then_some(())
                        .ok_or(())?;
                    self.pass()?;
                    self.expect("::")?;
                } else {
                    self.eat("::");
                }
                self.name("module_name", "")?;
                self.used()?;
                "use_statement"
            }
            "implicit" => {
                self.pass()?;
                self.implicit()?;
                "implicit_statement"
            }
            "import" => {
                self.import()?;
                return Ok(true);
            }
            "include" => {
                self.include()?;
                return Ok(true);
            }
            "public" | "private" => {
                self.pass()?;
                if self.eat("::") || !self.at_end(self.pos) {
                    self.list(|skim| {
                        if skim.generic_procedure()? {
                            return Ok(());
                        }
                        skim.name("identifier", "")
                    })?;
                }
                if word == "public" {
                    "public_statement"
                } else {
                    "private_statement"
                }
            }
            "save" => {
                self.pass()?;
                if !self.at_end(self.pos) {
                    self.saved()?;
                }
                "save_statement"
            }
            "bind" if next == "(" => {
                self.binding_to_c()?;
                self.saved()?;
                "bind_statement"
            }
            "parameter" if next == "(" => {
                self.pass()?;
                self.pass()?;
                self.list(|skim| {
                    let one = skim.mark()?;
                    skim.name("identifier", "")?;
                    skim.expect("=")?;
                    skim.expression()?;
                    skim.build.close(one, "parameter_assignment");
                    Ok(())
                })?;
                self.expect(")")?;
                "parameter_statement"
            }
            "namelist" | "common" if self.at_end(self.pos + 1) => return Err(()),
            "namelist" => {
                self.pass()?;
                while !self.at_end(self.pos) {
                    self.expect("/")?;
                    self.name("name", "")?;
                    self.expect("/")?;
                    self.list(|skim| {
                        // `/one/ a, /two/ b`
                        if skim.at("/") {
                            super::beyond_grammar();
                            return Ok(());
                        }
                        skim.name("identifier", "")
                    })?;
                }
                "namelist_statement"
            }
            "common" => {
                self.pass()?;
                while !self.at_end(self.pos) {
                    if self.eat("/") {
                        self.name("name", "")?;
                        self.expect("/")?;
                    } else if self.eat("//") {
                        super::beyond_grammar();
                    }
                    self.list(|skim| {
                        // `common a, /blk/ b`
                        if skim.at("/") {
                            super::beyond_grammar();
                            return Ok(());
                        }
                        skim.declarator("")
                    })?;
                }
                "common_statement"
            }
            "equivalence" if next == "(" => {
                self.pass()?;
                self.list(|skim| {
                    skim.expect("(")?;
                    skim.list(Self::reference)?;
                    skim.expect(")")
                })?;
                "equivalence_statement"
            }
            "data" => {
                self.pass()?;
                loop {
                    self.list(|skim| {
                        skim.operand()?;
                        let held = skim.build.last().map_or("", |last| last.kind);
                        matches!(
                            held,
                            "identifier"
                                | "implied_do_loop_expression"
                                | "call_expression"
                                | "derived_type_member_expression"
                        )
                        .then_some(())
                        .ok_or(())
                    })?;
                    self.data_value()?;
                    if self.at_end(self.pos) {
                        break;
                    }
                    self.eat(",");
                }
                "data_statement"
            }
            "enum" if next == "," => {
                self.pass()?;
                self.pass()?;
                self.binding_to_c()?;
                self.enumerators("enum", mark)?;
                return Ok(true);
            }
            "enumeration" if self.word_at(self.pos + 1) == "type" => {
                super::beyond_grammar();
                self.pass()?;
                self.pass()?;
                if self.eat(",") {
                    self.pass()?;
                }
                self.eat("::");
                self.name("type_name", "")?;
                self.enumerators("enumeration", mark)?;
                return Ok(true);
            }
            "entry" => {
                self.pass()?;
                self.name("name", "name")?;
                if self.at("(") {
                    self.parameters()?;
                }
                while !self.at_end(self.pos) {
                    if self.at_word("bind") {
                        self.binding_to_c()?;
                    } else {
                        self.expect_word("result")?;
                        self.expect("(")?;
                        self.name("identifier", "")?;
                        self.expect(")")?;
                    }
                }
                "entry_statement"
            }
            "pointer" if next == "(" => {
                // `pointer (p, x)` of Cray
                self.pass()?;
                self.list(|skim| {
                    skim.expect("(")?;
                    skim.name("identifier", "pointer")?;
                    skim.expect(",")?;
                    skim.declarator("target")?;
                    skim.expect(")")
                })?;
                "cray_pointer_declaration"
            }
            word if is_attribute(word) => {
                self.attribute_of_statement(word)?;
                self.eat("::");
                self.list(|skim| skim.declarator("declarator"))?;
                "variable_modification"
            }
            _ => return Ok(false),
        };
        self.build.close(mark, kind);
        Ok(true)
    }

    /// `intent(in)` in front of the names that it describes.
    fn attribute_of_statement(&mut self, word: &str) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        if word == "intent" {
            self.expect("(")?;
            self.intent()?;
        }
        self.build.close(mark, "type_qualifier");
        Ok(())
    }

    /// `, only: row, to => from, operator(+)`
    fn used(&mut self) -> Bail<()> {
        if self.at_end(self.pos) {
            return Ok(());
        }
        let mark = self.mark()?;
        self.expect(",")?;
        let only = self.at_word("only") && self.sign_at(self.pos + 1) == ":";
        if only {
            self.pass()?;
            self.pass()?;
            if self.at_end(self.pos) {
                self.build.close(mark, "included_items");
                return Ok(());
            }
        }
        self.list(|skim| {
            let one = skim.mark()?;
            if skim.sign_at(skim.pos + 1) == "=>" {
                skim.name("local_name", "")?;
                skim.pass()?;
                skim.name("identifier", "")?;
                skim.build.close(one, "use_alias");
                return Ok(());
            }
            let generic = skim.generic_procedure()?;
            if generic && skim.eat("=>") {
                // `operator(.a.) => operator(.b.)`
                super::beyond_grammar();
                return skim.generic_procedure()?.then_some(()).ok_or(());
            }
            if generic {
                return Ok(());
            }
            // Without `only` every name is a new one for another.
            only.then_some(()).ok_or(())?;
            skim.name("identifier", "")
        })?;
        if only {
            self.build.close(mark, "included_items");
        }
        Ok(())
    }

    /// `none`, `none(type, external)`, `real(8) (a-h, o-z)`
    fn implicit(&mut self) -> Bail<()> {
        if self.eat_word("none") {
            if self.eat("(") {
                self.list(|skim| {
                    matches!(skim.word_at(skim.pos), "type" | "external")
                        .then_some(())
                        .ok_or(())?;
                    skim.pass()
                })?;
                self.expect(")")?;
            }
            return Ok(());
        }
        self.list(|skim| {
            let after = skim.pos + 1 + usize::from(skim.at_word("double"));
            let behind = skim.behind_bracket(after);
            let bare =
                skim.sign_at(after) == "(" && (skim.at_end(behind) || skim.sign_at(behind) == ",");
            if bare && is_intrinsic_type(skim.word_at(skim.pos)) {
                let mark = skim.mark()?;
                while skim.pos < after {
                    skim.pass()?;
                }
                skim.build.close(mark, "intrinsic_type");
            } else {
                skim.a_type("")?;
            }
            skim.expect("(")?;
            skim.list(|skim| {
                let letter = |skim: &Self| skim.word_at(skim.pos).len() == 1;
                letter(skim).then_some(()).ok_or(())?;
                skim.pass()?;
                if skim.eat("-") {
                    letter(skim).then_some(()).ok_or(())?;
                    skim.pass()?;
                }
                Ok(())
            })?;
            skim.expect(")")
        })
    }

    fn import(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        if self.eat(",") {
            if self.eat_word("only") {
                self.expect(":")?;
            } else {
                matches!(self.word_at(self.pos), "none" | "all")
                    .then_some(())
                    .ok_or(())?;
                self.pass()?;
                self.at_end(self.pos).then_some(()).ok_or(())?;
            }
        } else {
            self.eat("::");
        }
        if !self.at_end(self.pos) {
            self.list(|skim| skim.name("identifier", ""))?;
        }
        self.build.close(mark, "import_statement");
        Ok(())
    }

    fn include(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        (self.kind(self.pos) == Some(Tok::Str))
            .then_some(())
            .ok_or(())?;
        self.leaf("filename", "path")?;
        self.build.close(mark, "include_statement");
        Ok(())
    }

    /// `a, /blk/`
    fn saved(&mut self) -> Bail<()> {
        self.eat("::");
        self.list(|skim| {
            if skim.eat("/") {
                skim.name("common_block", "")?;
                return skim.expect("/");
            }
            skim.name("identifier", "")
        })
    }

    /// The lines of an enumeration up to its end.
    fn enumerators(&mut self, unit: &str, mark: Mark) -> Bail<()> {
        self.end_statement()?;
        while self.at_word("enumerator") {
            let one = self.mark()?;
            self.pass()?;
            self.eat("::");
            self.list(Self::declared)?;
            self.end_statement()?;
            self.build.close(one, "enumerator_statement");
        }
        let word = self.word_at(self.pos);
        self.pass()?;
        if word == "end" {
            self.expect_word(unit)?;
            if unit == "enumeration" {
                self.expect_word("type")?;
            }
        } else {
            (word.strip_prefix("end") == Some(unit))
                .then_some(())
                .ok_or(())?;
        }
        if !self.at_end(self.pos) {
            self.name("name", "")?;
        }
        self.build.close(mark, "enum");
        Ok(())
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    /// One statement with its label and its end.
    fn statement(&mut self, place: Place) -> Bail<()> {
        let mut label = 0;
        if self.kind(self.pos) == Some(Tok::Number) {
            label = self.text_of(self.pos).parse().map_err(|_| ())?;
            self.leaf("statement_label", "")?;
            // A label may stand in front of the `end` of the unit.
            if self.at_unit_end() {
                return Ok(());
            }
        }
        let assigns = self.assigns();
        let word = self.word_at(self.pos);
        if !assigns {
            if word == "interface" || word == "abstract" && self.opens_interface() {
                return self.interface();
            }
            let next = self.sign_at(self.pos + 1);
            let named = !self.word_at(self.pos + 1).is_empty();
            if word == "type"
                && (named && self.word_at(self.pos + 1) != "is" || matches!(next, "," | "::"))
            {
                return self.derived_type();
            }
            if word == "format" && matches!(next, "(" | "(/") && label > 0 {
                self.format()?;
                return self.end_statement();
            }
            // `data` and `entry` stand between other statements, too.
            let late = matches!(word, "data" | "entry" | "include");
            if self.specification()? {
                if self.executing && !late && !self.blocks.iter().any(|block| block.word == "block")
                {
                    super::beyond_grammar();
                }
                return self.end_statement();
            }
        }
        // A module holds declarations.
        (place != Place::Module).then_some(()).ok_or(())?;
        self.executing = true;
        self.execute()?;
        self.end_statement()?;
        // The statement with the label of a loop closes it, together with those around it.
        while label > 0 && self.blocks.last().is_some_and(|last| last.label == label) {
            self.blocks.pop();
        }
        Ok(())
    }

    /// `(i5, 2(a, 1x))`
    fn format(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        let end = self.behind_bracket(self.pos);
        self.at_end(end).then_some(()).ok_or(())?;
        while self.pos < end {
            let known = match self.kind(self.pos) {
                Some(Tok::Punct) => matches!(
                    self.sign_at(self.pos),
                    "(" | ")" | "," | "/" | "//" | ":" | "::" | "*" | "." | "(/"
                ),
                _ => true,
            };
            if !known {
                super::beyond_grammar();
            }
            self.pass()?;
        }
        self.build.close(mark, "format_statement");
        Ok(())
    }

    fn open(&mut self, word: &'static str, named: bool) {
        self.blocks.push(Block {
            word,
            label: 0,
            named,
            turned: false,
        });
    }

    /// The innermost open block, which has to be of this kind.
    fn inside(&mut self, word: &str) -> Bail<&mut Block> {
        let last = self.blocks.last_mut();
        last.filter(|last| last.word == word).ok_or(())
    }

    /// `end do`, `endif`: closes the innermost block; false when no block ends here.
    fn closes_block(&mut self) -> Bail<bool> {
        let word = self.word_at(self.pos);
        let Some(joined) = word.strip_prefix("end") else {
            return Ok(false);
        };
        let split = joined.is_empty();
        let kind = if split {
            self.word_at(self.pos + 1)
        } else {
            joined
        };
        if !matches!(
            kind,
            "associate"
                | "block"
                | "critical"
                | "do"
                | "forall"
                | "if"
                | "select"
                | "team"
                | "where"
        ) || !split && self.sign_at(self.pos + 1) == "("
        {
            return Ok(false);
        }
        let named = self.inside(kind)?.named;
        self.blocks.pop();
        self.pass()?;
        if split {
            self.pass()?;
        }
        if kind == "team" && self.at("(") {
            self.arguments("argument_list")?;
        }
        self.block_name(named)?;
        Ok(true)
    }

    /// The name of a block behind one of its words.
    fn block_name(&mut self, named: bool) -> Bail<()> {
        if !self.at_end(self.pos) {
            named.then_some(()).ok_or(())?;
            self.name("block_label", "")?;
        }
        Ok(())
    }

    /// `(a > 1)`
    fn condition_of(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.expect("(")?;
        self.expression()?;
        self.expect(")")?;
        self.build.close(mark, "parenthesized_expression");
        Ok(())
    }

    /// Everything that is no declaration, without label and end.
    fn execute(&mut self) -> Bail<()> {
        // Nothing stands between `select case (a)` and its first `case`.
        let waits = self
            .blocks
            .last()
            .is_some_and(|last| last.word == "select" && !last.turned);
        let word = self.word_at(self.pos);
        if waits
            && (self.assigns() || !matches!(word, "case" | "class" | "rank" | "type"))
            && !word.starts_with("end")
        {
            return Err(());
        }
        if self.assigns() {
            return self.assignment();
        }
        let mark = self.mark()?;
        let named = self.sign_at(self.pos + 1) == ":" && !self.word_at(self.pos + 2).is_empty();
        if named {
            self.name("label", "")?;
            self.pass()?;
            matches!(
                self.word_at(self.pos),
                "associate"
                    | "block"
                    | "change"
                    | "critical"
                    | "do"
                    | "forall"
                    | "if"
                    | "select"
                    | "selectcase"
                    | "selecttype"
                    | "selectrank"
                    | "where"
            )
            .then_some(())
            .ok_or(())?;
        }
        let word = self.word_at(self.pos);
        let next = self.word_at(self.pos + 1);
        let called = self.sign_at(self.pos + 1) == "(";
        if self.closes_block()? {
            return Ok(());
        }
        match word {
            "if" if called => {
                self.pass()?;
                self.condition_of()?;
                if self.at_word("then") && !self.assigns() {
                    self.pass()?;
                    self.block_name(named)?;
                    self.open("if", named);
                } else if self.kind(self.pos) == Some(Tok::Number) {
                    self.labels()?;
                } else {
                    self.action()?;
                }
            }
            "elseif" | "else" => {
                if word == "else" && next == "where" {
                    self.pass()?;
                    return self.elsewhere();
                }
                let block = self.inside("if")?;
                let named = block.named;
                (!block.turned).then_some(()).ok_or(())?;
                self.pass()?;
                if word == "elseif" || self.at_word("if") && self.sign_at(self.pos + 1) == "(" {
                    if word == "else" {
                        self.pass()?;
                    }
                    self.condition_of()?;
                    self.expect_word("then")?;
                } else {
                    self.inside("if")?.turned = true;
                }
                self.block_name(named)?;
            }
            "elsewhere" => return self.elsewhere(),
            "do" => self.do_loop(named)?,
            "where" if called => {
                self.pass()?;
                self.condition_of()?;
                if self.at_end(self.pos) {
                    self.open("where", named);
                } else {
                    self.action()?;
                }
            }
            "forall" if called => {
                self.pass()?;
                self.concurrent_header()?;
                if self.at_end(self.pos) {
                    self.open("forall", named);
                } else {
                    self.action()?;
                }
            }
            "select" | "selectcase" | "selecttype" | "selectrank" => {
                self.pass()?;
                if word == "select" {
                    matches!(next, "case" | "type" | "rank")
                        .then_some(())
                        .ok_or(())?;
                    self.pass()?;
                }
                self.expect("(")?;
                if self.sign_at(self.pos + 1) == "=>" {
                    self.name("identifier", "")?;
                    self.pass()?;
                }
                self.expression()?;
                self.expect(")")?;
                self.open("select", named);
            }
            "case" | "rank" => {
                let block = self.inside("select")?;
                block.turned = true;
                let named = block.named;
                self.pass()?;
                // The grammar takes `rank (*)` for a call.
                if let Some(token) = self.tok(self.pos - 1).filter(|_| word == "rank") {
                    super::beyond_grammar_at(token.start as usize);
                }
                if !self.eat_word("default") {
                    self.arguments("case_value_range_list")?;
                }
                self.block_name(named)?;
            }
            "type" | "class" if matches!(next, "is" | "default") => {
                let block = self.inside("select")?;
                block.turned = true;
                let named = block.named;
                self.pass()?;
                self.pass()?;
                if next == "is" {
                    self.expect("(")?;
                    if is_intrinsic_type(self.word_at(self.pos)) {
                        self.a_type("type")?;
                    } else {
                        self.name("identifier", "type")?;
                        self.type_kind()?;
                    }
                    self.expect(")")?;
                }
                self.block_name(named)?;
            }
            "associate" if called => {
                self.pass()?;
                self.pass()?;
                self.list(|skim| {
                    let one = skim.mark()?;
                    skim.name("identifier", "name")?;
                    skim.expect("=>")?;
                    skim.expression()?;
                    skim.build.close(one, "association");
                    Ok(())
                })?;
                self.expect(")")?;
                self.open("associate", named);
            }
            "block" if self.at_end(self.pos + 1) => {
                self.pass()?;
                self.open("block", named);
            }
            "critical" => {
                self.pass()?;
                if self.at("(") {
                    self.arguments("argument_list")?;
                }
                self.open("critical", named);
            }
            "change" if next == "team" => {
                self.pass()?;
                self.pass()?;
                self.arguments("argument_list")?;
                self.open("team", named);
            }
            _ => return self.action(),
        }
        self.build.close(mark, "block_statement");
        Ok(())
    }

    fn elsewhere(&mut self) -> Bail<()> {
        let named = self.inside("where")?.named;
        self.pass()?;
        if self.at("(") {
            self.condition_of()?;
        }
        self.block_name(named)
    }

    /// `10, 20, 30`
    fn labels(&mut self) -> Bail<()> {
        self.list(Self::whole_number)
    }

    /// Takes a number of digits alone.
    fn whole_number(&mut self) -> Bail<()> {
        let digits = self
            .text_of(self.pos)
            .bytes()
            .all(|byte| byte.is_ascii_digit());
        (self.kind(self.pos) == Some(Tok::Number) && digits)
            .then_some(())
            .ok_or(())?;
        self.pass()
    }

    /// `do i = 1, 10`, `do 10 while (a)`, `do concurrent (i = 1:n)`
    fn do_loop(&mut self, named: bool) -> Bail<()> {
        self.pass()?;
        let mut label = 0;
        if self.kind(self.pos) == Some(Tok::Number) {
            label = self.text_of(self.pos).parse().map_err(|_| ())?;
            self.pass()?;
        }
        self.eat(",");
        if self.at_word("while") && self.sign_at(self.pos + 1) == "(" {
            self.pass()?;
            self.condition_of()?;
        } else if self.at_word("concurrent") && self.sign_at(self.pos + 1) == "(" {
            self.pass()?;
            self.concurrent_header()?;
            while !self.at_end(self.pos) {
                self.locality()?;
            }
        } else if !self.at_end(self.pos) {
            self.loop_control()?;
        }
        self.open("do", named);
        if let Some(block) = self.blocks.last_mut() {
            block.label = label;
        }
        Ok(())
    }

    /// `i = 1, n, 2`
    fn loop_control(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("identifier", "")?;
        self.expect("=")?;
        self.expression()?;
        self.expect(",")?;
        self.expression()?;
        if self.eat(",") {
            self.expression()?;
        }
        self.build.close(mark, "loop_control_expression");
        Ok(())
    }

    /// `(integer :: i = 1:n, j = 1:m:2, a(i) > 0)`
    fn concurrent_header(&mut self) -> Bail<()> {
        self.expect("(")?;
        if is_intrinsic_type(self.word_at(self.pos)) && !self.assigns() {
            self.a_type("type")?;
            self.expect("::")?;
        }
        self.list(|skim| {
            if skim.sign_at(skim.pos + 1) != "=" {
                return skim.expression();
            }
            let one = skim.mark()?;
            skim.name("identifier", "")?;
            skim.pass()?;
            skim.expression()?;
            skim.expect(":")?;
            skim.expression()?;
            if skim.eat(":") {
                skim.expression()?;
            }
            skim.build.close(one, "triplet_spec");
            Ok(())
        })?;
        self.expect(")")
    }

    /// `local(a, b)`, `default(none)`, `reduce(+: s)`
    fn locality(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        matches!(
            word,
            "local" | "local_init" | "shared" | "default" | "reduce"
        )
        .then_some(())
        .ok_or(())?;
        self.pass()?;
        self.expect("(")?;
        if word == "default" {
            self.expect_word("none")?;
            return self.expect(")");
        }
        if word == "reduce" {
            self.pass()?;
            self.expect(":")?;
        }
        self.list(|skim| skim.name("identifier", ""))?;
        self.expect(")")
    }

    fn assignment(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if only_leads(self.word_at(self.pos)) {
            super::beyond_grammar();
        }
        self.reference()?;
        let kind = if self.eat("=") {
            "assignment_statement"
        } else {
            self.expect("=>")?;
            "pointer_association_statement"
        };
        self.expression()?;
        self.build.close(mark, kind);
        Ok(())
    }

    /// A statement that may follow `if (a)`.
    fn action(&mut self) -> Bail<()> {
        if self.assigns() {
            return self.assignment();
        }
        let mark = self.mark()?;
        let word = self.word_at(self.pos);
        let next = self.word_at(self.pos + 1);
        let called = self.sign_at(self.pos + 1) == "(";
        let ends = self.at_end(self.pos + 1);
        let kind = match word {
            "call" => {
                self.pass()?;
                self.called()?;
                "subroutine_call"
            }
            "continue" if ends => {
                self.pass()?;
                "keyword_statement"
            }
            "cycle" | "exit" => {
                self.pass()?;
                if !self.at_end(self.pos) {
                    self.name("identifier", "")?;
                }
                "keyword_statement"
            }
            "return" => {
                self.pass()?;
                if !self.at_end(self.pos) {
                    self.expression()?;
                }
                "keyword_statement"
            }
            "goto" | "go" if word == "goto" || next == "to" => {
                self.pass()?;
                if word == "go" {
                    self.pass()?;
                }
                if self.kind(self.pos) == Some(Tok::Number) {
                    self.whole_number()?;
                } else if self.eat("(") {
                    self.labels()?;
                    self.expect(")")?;
                    self.eat(",");
                    self.expression()?;
                } else {
                    self.name("identifier", "")?;
                    self.eat(",");
                    if self.eat("(") {
                        self.labels()?;
                        self.expect(")")?;
                    } else {
                        super::beyond_grammar();
                    }
                }
                "keyword_statement"
            }
            "stop" | "error" if word == "stop" || next == "stop" => {
                self.pass()?;
                if word == "error" {
                    self.pass()?;
                }
                if !self.at_end(self.pos) && !self.at(",") {
                    self.expression()?;
                }
                if self.eat(",") {
                    self.expect_word("quiet")?;
                    self.expect("=")?;
                    self.expression()?;
                }
                "stop_statement"
            }
            "read" | "write" | "print" | "open" | "close" | "inquire" | "backspace" | "endfile"
            | "flush" | "rewind" | "wait"
                if !ends || word == "flush" =>
            {
                self.input_output(word)?;
                "input_output_statement"
            }
            "pause" => {
                self.pass()?;
                if !self.at_end(self.pos) {
                    self.operand()?;
                }
                "file_position_statement"
            }
            "allocate" if called => {
                self.pass()?;
                self.pass()?;
                if self.names_type() {
                    self.a_type_of_values()?;
                    self.expect("::")?;
                }
                (self.sign_at(self.pos + 1) != "=")
                    .then_some(())
                    .ok_or(())?;
                self.list(Self::allocated)?;
                self.expect(")")?;
                "allocate_statement"
            }
            "deallocate" | "nullify" if called => {
                self.pass()?;
                self.pass()?;
                (self.sign_at(self.pos + 1) != "=")
                    .then_some(())
                    .ok_or(())?;
                self.list(|skim| {
                    if skim.sign_at(skim.pos + 1) == "=" {
                        return skim.argument();
                    }
                    skim.reference()
                })?;
                self.expect(")")?;
                "deallocate_statement"
            }
            "assign" if self.kind(self.pos + 1) == Some(Tok::Number) => {
                self.pass()?;
                self.pass()?;
                self.expect_word("to")?;
                self.name("identifier", "")?;
                "assign_statement"
            }
            "sync" | "form" | "event" | "fail" | "notify" if !next.is_empty() => {
                self.pass()?;
                self.pass()?;
                if self.at("(") {
                    self.arguments("argument_list")?;
                }
                "coarray_statement"
            }
            "lock" | "unlock" if called => {
                self.pass()?;
                self.arguments("argument_list")?;
                "coarray_statement"
            }
            "include" => return self.include(),
            "" => return Err(()),
            // A macro of the preprocessor: `ASSERT(a > 0)`.
            _ if called => {
                self.reference()?;
                let whole = self
                    .build
                    .last()
                    .is_some_and(|last| last.kind == "call_expression");
                return whole.then_some(()).ok_or(());
            }
            _ => return Err(()),
        };
        self.build.close(mark, kind);
        Ok(())
    }

    /// `row%load(1)`: the last list of arguments belongs to the call.
    fn called(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("identifier", "")?;
        loop {
            if self.at("(") {
                let behind = self.behind_bracket(self.pos);
                if self.at_end(behind) {
                    self.build.field("subroutine");
                    return self.arguments("argument_list");
                }
                self.arguments("argument_list")?;
                self.build.close(mark, "call_expression");
            } else if self.eat("%") {
                self.name("type_member", "")?;
                self.build.close(mark, "derived_type_member_expression");
            } else {
                self.build.field("subroutine");
                return self.at_end(self.pos).then_some(()).ok_or(());
            }
        }
    }

    /// `allocate(row :: a)`: a type stands in front of what is allocated.
    fn names_type(&self) -> bool {
        let mut at = self.pos;
        while !self.at_end(at) {
            match self.sign_at(at) {
                "::" => return true,
                "(" | "[" => at = self.behind_bracket(at),
                "," | ")" => return false,
                _ => at += 1,
            }
        }
        false
    }

    /// `a(n)`, `b%c(m)`, `stat=e`: the bounds behind the last name are no arguments.
    fn allocated(&mut self) -> Bail<()> {
        if self.sign_at(self.pos + 1) == "=" {
            return self.argument();
        }
        let mark = self.mark()?;
        self.name("identifier", "allocation")?;
        loop {
            if self.at("(") {
                let behind = self.behind_bracket(self.pos);
                self.build.field("");
                if matches!(self.sign_at(behind), "%" | "(") {
                    self.arguments("argument_list")?;
                    self.build.close(mark, "call_expression");
                } else {
                    self.arguments("size")?;
                    self.build.close(mark, "sized_allocation");
                }
            } else if self.at("[") {
                self.build.field("");
                self.coindex()?;
                self.build.close(mark, "coarray_allocation");
            } else if self.eat("%") {
                self.build.field("");
                self.name("type_member", "")?;
                self.build.close(mark, "derived_type_member_expression");
            } else {
                return Ok(());
            }
        }
    }

    /// `(u, '(a)', iostat=e)`: the unit and the format first, then arguments with names.
    fn control_list(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.pass()?;
        let mut places = 0;
        self.list(|skim| {
            if skim.sign_at(skim.pos + 1) == "=" {
                places = 2;
                return skim.argument();
            }
            places += 1;
            (places <= 2).then_some(()).ok_or(())?;
            if skim.at("*") {
                return skim.pass();
            }
            let from = skim.pos;
            skim.expression()?;
            skim.gives_value(from).then_some(()).ok_or(())
        })?;
        self.end_of_arguments()?;
        self.build.close(mark, "io_arguments");
        Ok(())
    }

    /// What was read since `from` compares nothing and has no sign in front.
    fn gives_value(&self, from: usize) -> bool {
        let mut at = from;
        if matches!(self.sign_at(at), "+" | "-" | ".not.") {
            return false;
        }
        while at < self.pos {
            match self.sign_at(at) {
                "(" | "(/" | "[" => at = self.behind_bracket(at),
                "+" | "-" | "*" | "/" | "**" | "//" => at += 1,
                sign if is_operator(sign) => return false,
                _ => at += 1,
            }
        }
        true
    }

    /// `read (u, *) a`, `print *, a`, `open (unit=u)`, `rewind u`
    fn input_output(&mut self, word: &str) -> Bail<()> {
        self.pass()?;
        if matches!(word, "open" | "close" | "inquire" | "write") {
            self.at("(").then_some(()).ok_or(())?;
        }
        let behind = self.behind_bracket(self.pos);
        let listed = self.at("(")
            && word != "print"
            && (self.at_end(behind) || matches!(word, "read" | "write" | "inquire"))
            && self.sign_at(behind) != ",";
        if listed {
            self.control_list()?;
            self.eat(",");
            if self.at_end(self.pos) {
                return Ok(());
            }
            return self.list(Self::expression);
        }
        if self.at_end(self.pos) {
            return Ok(());
        }
        if !self.eat("*") {
            let from = self.pos;
            self.expression()?;
            self.gives_value(from).then_some(()).ok_or(())?;
        }
        if self.eat(",") {
            matches!(word, "read" | "print").then_some(()).ok_or(())?;
            return self.list(Self::expression);
        }
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// Operands with signs between them. Which sign binds tighter changes no fact, so they stand
    /// side by side in one node.
    fn expression(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            let mark = skim.mark()?;
            let mut signs = 0;
            loop {
                while matches!(skim.sign_at(skim.pos), "+" | "-" | ".not.")
                    || skim.at_own_operator()
                {
                    skim.pass()?;
                    signs += 1;
                }
                skim.operand()?;
                // `/)` closes a list of values.
                let closes = skim.at("/") && skim.sign_at(skim.pos + 1) == ")";
                if closes || !is_operator(skim.sign_at(skim.pos)) {
                    break;
                }
                skim.pass()?;
                signs += 1;
            }
            if signs > 0 {
                skim.build.close(mark, "operation");
            }
            if skim.eat("?") {
                skim.expression()?;
                skim.expect(":")?;
                skim.expression()?;
                skim.build.close(mark, "conditional_expression");
            }
            Ok(())
        })
    }

    /// `.cross.` in front of an operand
    fn at_own_operator(&self) -> bool {
        let sign = self.sign_at(self.pos);
        is_operator(sign)
            && sign.starts_with('.')
            && !matches!(
                sign,
                ".and."
                    | ".or."
                    | ".eqv."
                    | ".neqv."
                    | ".eq."
                    | ".ne."
                    | ".lt."
                    | ".le."
                    | ".gt."
                    | ".ge."
            )
    }

    /// `name(1)%part[2]`: a name with everything behind it.
    fn reference(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        self.name("identifier", "")?;
        self.behind_operand(mark)
    }

    fn behind_operand(&mut self, mark: Mark) -> Bail<()> {
        loop {
            if self.at("(") || self.at("(/") && self.touches(self.pos.saturating_sub(1)) {
                self.arguments("argument_list")?;
                self.build.close(mark, "call_expression");
            } else if self.eat("%") {
                self.name("type_member", "")?;
                self.build.close(mark, "derived_type_member_expression");
            } else if self.at("[") {
                self.coindex()?;
                self.build.close(mark, "coarray_expression");
            } else {
                return Ok(());
            }
        }
    }

    fn operand(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        match self.kind(self.pos).ok_or(())? {
            Tok::Number => {
                self.pass()?;
                self.literal_kind()?;
                self.build.close(mark, "number_literal");
                Ok(())
            }
            Tok::Str => {
                self.pass()?;
                // `'FF'x`
                if self.touches(self.pos - 1)
                    && matches!(self.word_at(self.pos), "b" | "o" | "z" | "x")
                {
                    if self.at_word("x") {
                        super::beyond_grammar();
                    }
                    self.pass()?;
                }
                self.build.close(mark, "string_literal");
                self.behind_operand(mark)
            }
            Tok::Word => self.word_operand(mark),
            Tok::Punct => match self.text_of(self.pos) {
                ".true." | ".false." => {
                    self.pass()?;
                    self.literal_kind()?;
                    self.build.close(mark, "boolean_literal");
                    Ok(())
                }
                ".nil." => self.pass(),
                "(/" => {
                    self.pass()?;
                    self.values()?;
                    self.expect("/")?;
                    self.expect(")")?;
                    self.build.close(mark, "array_literal");
                    Ok(())
                }
                "[" => {
                    self.pass()?;
                    self.values()?;
                    self.expect("]")?;
                    self.build.close(mark, "array_literal");
                    Ok(())
                }
                "(" => self.group(mark),
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    /// `1.0_rk`: takes the kind behind a literal.
    fn literal_kind(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        if !word.starts_with('_') || !self.touches(self.pos.saturating_sub(1)) {
            return Ok(());
        }
        let token = self.tok(self.pos).ok_or(())?;
        (word.len() > 1).then_some(()).ok_or(())?;
        if !word[1..].starts_with(|ch: char| ch.is_ascii_digit()) {
            let name = Token {
                start: token.start + 1,
                ..*token
            };
            self.build.leaf(&name, "identifier", true);
            self.build.field("kind");
        }
        self.pass()
    }

    fn word_operand(&mut self, mark: Mark) -> Bail<()> {
        let token = self.tok(self.pos).ok_or(())?;
        let word = self.text_of(self.pos);
        let quoted = self.kind(self.pos + 1) == Some(Tok::Str)
            && self.touches(self.pos)
            && !self
                .text_of(self.pos + 1)
                .starts_with(|ch: char| ch.is_ascii_digit());
        if quoted {
            if matches!(word, "b" | "o" | "z" | "x") {
                if word == "x" {
                    super::beyond_grammar();
                }
                self.pass()?;
                self.pass()?;
                self.build.close(mark, "number_literal");
                return Ok(());
            }
            // `ck_'text'`
            (word.len() > 1 && word.ends_with('_'))
                .then_some(())
                .ok_or(())?;
            let name = Token {
                end: token.end - 1,
                ..*token
            };
            self.build.leaf(&name, "identifier", true);
            self.build.field("kind");
            self.pass()?;
            self.pass()?;
            self.build.close(mark, "string_literal");
            return self.behind_operand(mark);
        }
        if word == "null" && self.sign_at(self.pos + 1) == "(" {
            self.pass()?;
            self.pass()?;
            if !self.at(")") {
                self.reference()?;
                self.build.field("mold");
            }
            self.expect(")")?;
            self.build.close(mark, "null_literal");
            return Ok(());
        }
        self.reference()
    }

    /// `integer :: 1, 2`, `a, b`, nothing: what stands in a list of values.
    fn values(&mut self) -> Bail<()> {
        if self.names_type_of_values() {
            self.a_type_of_values()?;
            self.expect("::")?;
        }
        if self.at("]") || self.at("/") {
            return Ok(());
        }
        self.list(Self::expression)
    }

    /// The type in front of `::` in `allocate` and in a list of values: `real(rk)`, `row(4)`.
    fn a_type_of_values(&mut self) -> Bail<()> {
        let word = self.word_at(self.pos);
        if is_intrinsic_type(word) {
            return self.a_type("type");
        }
        if matches!(word, "type" | "class") && self.sign_at(self.pos + 1) == "(" {
            super::beyond_grammar();
            return self.a_type("type");
        }
        self.name("identifier", "type")?;
        if self.at("(") {
            super::beyond_grammar();
            self.type_kind()?;
        }
        Ok(())
    }

    fn names_type_of_values(&self) -> bool {
        let word = self.word_at(self.pos);
        let mut at = self.pos + 1 + usize::from(word == "double");
        if self.sign_at(at) == "*" {
            at += 2;
        } else if self.sign_at(at) == "(" {
            at = self.behind_bracket(at);
        }
        let names = !word.is_empty() && self.sign_at(at) == "::";
        // `[row :: a, b]`: the grammar knows no own type without its word there.
        if names && !is_intrinsic_type(word) {
            super::beyond_grammar();
        }
        names
    }

    /// `(a)`, `(1.0, 2.0)`, `(f(i), i = 1, n)`
    fn group(&mut self, mark: Mark) -> Bail<()> {
        self.pass()?;
        let first = self.pos;
        self.expression()?;
        let mut count = 1;
        while self.eat(",") {
            let typed = is_intrinsic_type(self.word_at(self.pos)) && !self.assigns();
            if typed && self.names_type() {
                self.a_type("type")?;
                self.expect("::")?;
            }
            if self.sign_at(self.pos + 1) == "=" {
                self.loop_control()?;
                self.expect(")")?;
                self.build.close(mark, "implied_do_loop_expression");
                return Ok(());
            }
            (!typed).then_some(()).ok_or(())?;
            self.expression()?;
            count += 1;
        }
        self.expect(")")?;
        if count == 1 {
            self.build.close(mark, "parenthesized_expression");
            return Ok(());
        }
        // The parts of a complex number are literals or names, each with one sign at most.
        let mut from = first;
        for _ in 0..2 {
            from += usize::from(matches!(self.sign_at(from), "+" | "-"));
            let kind = usize::from(self.word_at(from + 1).starts_with('_'));
            let part = matches!(self.kind(from), Some(Tok::Number | Tok::Word));
            (part && matches!(self.sign_at(from + 1 + kind), "," | ")"))
                .then_some(())
                .ok_or(())?;
            from += 2 + kind;
        }
        (count == 2).then_some(()).ok_or(())?;
        self.build.close(mark, "complex_literal");
        Ok(())
    }

    /// The bracket behind a list of arguments. `open(unit=u ENCODING)`: a macro brings further
    /// ones with their comma.
    fn end_of_arguments(&mut self) -> Bail<()> {
        if self.preprocessed && !self.word_at(self.pos).is_empty() {
            super::beyond_grammar();
            self.pass()?;
        }
        self.expect(")")
    }

    /// `(1, b=2, :, *)` as a node of this kind
    fn arguments(&mut self, kind: &'static str) -> Bail<()> {
        self.deeper(|skim| {
            let mark = skim.mark()?;
            if skim.at("(/") {
                // `f(/1, 2/)` opens a list of values behind its bracket: too rare to split.
                return Err(());
            }
            skim.expect("(")?;
            if !skim.eat(")") {
                skim.list(Self::argument)?;
                skim.end_of_arguments()?;
            }
            skim.build.close(mark, kind);
            Ok(())
        })
    }

    /// `1`, `name = 2`, `1:n:2`, `:`, `*`, `..`
    fn argument(&mut self) -> Bail<()> {
        let mark = self.mark()?;
        if self.kind(self.pos) == Some(Tok::Word) && self.sign_at(self.pos + 1) == "=" {
            self.name("identifier", "name")?;
            self.pass()?;
            if !self.eat("*") && !self.eat(":") {
                self.expression()?;
                self.build.field("value");
            }
            self.build.close(mark, "keyword_argument");
            return Ok(());
        }
        if self.at("*") {
            self.leaf("assumed_size", "")?;
            // `*10` names the place where a subroutine returns to.
            if self.kind(self.pos) == Some(Tok::Number) {
                super::beyond_grammar();
                self.pass()?;
            }
            return Ok(());
        }
        if self.at("..") {
            return self.leaf("assumed_rank", "");
        }
        if self.eat("@") {
            self.argument()?;
            self.build.close(mark, "multiple_subscript");
            return Ok(());
        }
        let bound = |skim: &Self| matches!(skim.sign_at(skim.pos), ":" | "::" | "," | ")" | "]");
        if !bound(self) {
            self.expression()?;
        }
        if !matches!(self.sign_at(self.pos), ":" | "::") {
            // Nothing stands between two commas.
            let empty = self.build.last().is_none_or(|last| last.end <= mark.start);
            return (!empty).then_some(()).ok_or(());
        }
        let double = self.at("::");
        self.pass()?;
        if !double && !bound(self) && !self.eat("*") {
            self.expression()?;
        }
        if double || self.eat(":") {
            self.expression()?;
        }
        self.build.close(mark, "extent_specifier");
        Ok(())
    }
}

// ---- facts ----

/// The places of the query `fortran.scm` in a tree.
fn places<'a>(tree: &Tree<'a>) -> Places<'a> {
    let mut places = Places::default();
    for (index, node) in tree.nodes.iter().enumerate() {
        let Some(parent) = tree.parent(index) else {
            continue;
        };
        let around = tree.kind(parent);
        let text = tree.text(index);
        let mut define = |node: usize, kind: SymKind| {
            places.defs.push(RawDef {
                node,
                name: index,
                kind,
                text,
                owner: None,
            });
        };
        let whole = tree.parent(parent).unwrap_or(parent);
        match (node.kind, around) {
            ("program", _) => places.entry = true,
            ("name", "module_statement" | "submodule_statement" | "program_statement") => {
                define(whole, SymKind::Mod);
            }
            (
                "name",
                "subroutine_statement" | "function_statement" | "module_procedure_statement",
            ) => define(whole, SymKind::Fn),
            ("name", "interface_statement") => define(whole, SymKind::Iface),
            ("type_name", "derived_type_statement") => define(whole, SymKind::Struct),
            ("method_name", "procedure_statement")
                if tree.parent_kind(parent) == "derived_type_procedures" =>
            {
                define(index, SymKind::Method);
            }
            ("identifier", "binding_name") => {
                let bound = tree.parent(whole);
                let types = bound.is_some_and(|bound| {
                    matches!(
                        tree.kind(bound),
                        "procedure_statement" | "generic_statement"
                    ) && tree.parent_kind(bound) == "derived_type_procedures"
                });
                if types {
                    define(whole, SymKind::Method);
                }
            }
            ("identifier", "variable_declaration" | "init_declarator" | "sized_declarator") => {
                if let Some((node, kind)) = declared(tree, index, parent) {
                    define(node, kind);
                }
            }
            ("module_name", "use_statement") | ("filename", "include_statement") => {
                places.imports.push(Import {
                    spec: engine::unquote(text).into(),
                    line: tree.nodes[parent].line,
                    ..Import::default()
                });
            }
            ("type_name", "derived_type") => places.refs.push(RawRef {
                kind: RefKind::Type,
                node: index,
                name: text,
                qualifier: None,
                arity: NO_ARITY,
            }),
            _ => {}
        }
        if let Some(found) = called(tree, index, parent) {
            places.refs.push(found);
        }
        if around == "subroutine_call"
            && node.field == "subroutine"
            && text.eq_ignore_ascii_case("get_environment_variable")
        {
            let list = tree.child_of(parent, "argument_list");
            let first = list.and_then(|list| tree.kids(list).first().map(|&first| first as usize));
            if let Some(first) = first.filter(|&first| tree.kind(first) == "string_literal") {
                places
                    .envs
                    .push((engine::unquote(tree.text(first)), parent));
            }
        }
    }
    places
}

/// The node and the kind of a constant or variable that a module declares at this name. A program
/// shares only its constants.
fn declared(tree: &Tree, name: usize, parent: usize) -> Option<(usize, SymKind)> {
    let mut node = name;
    let mut declaration = parent;
    // `limit(2) = 5`: the node around the shape, then the one around the value.
    if tree.kind(declaration) == "sized_declarator" && !leads(tree, name) {
        return None;
    }
    while matches!(
        tree.kind(declaration),
        "sized_declarator" | "init_declarator"
    ) {
        node = declaration;
        declaration = tree.parent(declaration)?;
    }
    let shaped = tree.kind(node) == "init_declarator" && node != parent;
    let given = tree.kind(node) == "init_declarator";
    if tree.kind(declaration) != "variable_declaration"
        || shaped
        || given && tree.nodes[name].field != "left"
        || !given && tree.nodes[node].field != "declarator"
    {
        return None;
    }
    let typed = tree
        .child(declaration, "type")
        .is_some_and(|written| matches!(tree.kind(written), "intrinsic_type" | "derived_type"));
    let constant = given
        && tree.kids(declaration).iter().any(|&kid| {
            let kid = kid as usize;
            tree.kind(kid) == "type_qualifier" && tree.text(kid).eq_ignore_ascii_case("parameter")
        });
    match tree.parent_kind(declaration) {
        "module" | "program" if constant => Some((node, SymKind::Const)),
        "module" if typed => Some((node, SymKind::Var)),
        _ => None,
    }
}

/// No other node with a name stands in front of it.
fn leads(tree: &Tree, node: usize) -> bool {
    tree.before(node).is_none()
}

/// The call that a name makes: `load(1)`, `row%load(1)`, `call row%load`.
fn called<'a>(tree: &Tree<'a>, index: usize, parent: usize) -> Option<RawRef<'a>> {
    let node = &tree.nodes[index];
    let inherits = tree.kind(parent) == "base_type_specifier";
    let mut qualifier = None;
    let mut callee = index;
    if node.kind == "type_member" && tree.kind(parent) == "derived_type_member_expression" {
        let object = tree.kids(parent).first().map(|&object| object as usize);
        qualifier = object.map(|object| tree.text(object));
        callee = parent;
    } else if node.kind != "identifier" {
        return None;
    }
    let call = tree.parent(callee)?;
    let calls = tree.kind(call) == "call_expression" && leads(tree, callee)
        || tree.kind(call) == "subroutine_call" && tree.nodes[callee].field == "subroutine";
    if !calls && !inherits {
        return None;
    }
    Some(RawRef {
        kind: if inherits {
            RefKind::Inherit
        } else {
            RefKind::Call
        },
        node: index,
        name: tree.text(index),
        qualifier,
        arity: if inherits {
            0
        } else {
            argument_count(tree, call)
        },
    })
}

/// The arguments of a call; a call without a list says nothing.
fn argument_count(tree: &Tree, call: usize) -> u8 {
    let Some(list) = tree.child_of(call, "argument_list") else {
        return NO_ARITY;
    };
    let arguments = tree.kids(list).iter().filter(|&&kid| {
        let kid = &tree.nodes[kid as usize];
        kid.named && kid.kind != "comment"
    });
    u8::try_from(arguments.count()).unwrap_or(NO_ARITY - 1)
}

/// What a name does where it stands, as `tree_reads` judges it in the tree of the grammar.
fn role(tree: &Tree, name: usize) -> Role {
    let field = tree.nodes[name].field;
    let Some(parent) = tree.parent(name) else {
        return Role::Other;
    };
    match (tree.kind(parent), field) {
        // `real(rk)` and `character(kind=ck)` spell a type, `character(limit)` reads a length.
        ("kind", _)
            if !tree.parent(parent).is_some_and(|held| {
                tree.text(held)
                    .to_ascii_lowercase()
                    .starts_with("character")
            }) =>
        {
            Role::Other
        }
        ("keyword_argument", _) if in_kind(tree, parent) && names_kind(tree, parent) => Role::Other,
        (_, "declarator") | ("init_declarator", "left") => Role::Declared,
        ("sized_declarator", _) if leads(tree, name) => Role::Declared,
        ("parameters" | "function_result", _) => Role::Declared,
        ("call_expression", _) if leads(tree, name) => Role::Other,
        ("keyword_argument", "name") | ("subroutine_call", "subroutine") => Role::Other,
        ("included_items" | "use_alias" | "private_statement" | "public_statement", _)
        | ("base_type_specifier", _) => Role::Other,
        _ => Role::Read,
    }
}

fn in_kind(tree: &Tree, node: usize) -> bool {
    let mut around = tree.parent(node);
    while let Some(node) = around {
        if tree.kind(node) == "kind" {
            return true;
        }
        around = tree.parent(node);
    }
    false
}

fn names_kind(tree: &Tree, argument: usize) -> bool {
    tree.child(argument, "name")
        .is_some_and(|name| tree.text(name).len() == "kind".len())
}

/// The reads of constants and variables.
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
        if reader.matters(word) {
            let node = &tree.nodes[name];
            reader.note(role(tree, name), node.start, word, node.line);
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
}

#[cfg(all(test, feature = "lang-fortran"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives a Fortran file.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Fortran, path, Some(source))
                .expect("Fortran pack");
        let reads = crate::extract::tree_reads::hook(FileType::Fortran).expect("reads of Fortran");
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
            crate::extract::lang::lookup_for_source(FileType::Fortran, path, Some(source))
                .expect("Fortran pack");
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
        ("empty.f90", ""),
        (
            "module.f90",
            "! Sells rows.\nmodule store\n  use rows, only: row, all => every\n  use, intrinsic :: iso_c_binding\n  implicit none\n  private :: hidden\n  integer, parameter :: limit = 5, sizes(2) = [1, limit]\n  real(limit) :: price\n  type(row) :: first, rest(10)\ncontains\n  ! Opens it. Twice.\n  subroutine open_it(a, b) ! x\n    integer, intent(in) :: a\n    call load(a, limit)\n    price = b\n  end subroutine open_it\nend module store\n",
        ),
        (
            "program.f90",
            "program shop\n  integer, parameter :: n = 3\n  integer :: i, a(n)\n  do i = 1, n\n    a(i) = i\n  end do\n  call get_environment_variable('HOME', h)\n  print *, a(1), 'done'\nend program\n",
        ),
        (
            "types.f90",
            "module m\n  ! A row.\n  type, extends(base) :: row\n    private\n    integer :: id = 1\n    class(row), pointer :: next => null()\n  contains\n    ! Runs.\n    procedure :: run\n    procedure, pass(this) :: load => load_row, save\n    ! Both.\n    generic :: add => add_one, add_all\n    procedure(face), deferred :: draw\n    final :: done\n  end type row\nend module\n",
        ),
        (
            "interfaces.f90",
            "module m\n  interface to_text\n    module procedure one, two\n  end interface to_text\n  interface\n    function f(x) result(y) bind(c, name='f')\n      real :: x, y\n    end function\n  end interface\n  interface operator(+)\n    procedure add\n  end interface\nend module\n",
        ),
        (
            "submodule.f90",
            "submodule (store:part) more\ncontains\n  module procedure run\n    x = 1\n  end procedure run\n  pure integer function f(a)\n    f = a\n  contains\n    subroutine inner\n    end subroutine\n  end function f\nend submodule more\n",
        ),
        (
            "calls.f90",
            "subroutine s\n  call a%b(1)%run(x, k=2)\n  call stop_it\n  y = f(1)(2:3) + a%g() * h(i)%z\n  if (ready(x)) call run()\n  p => rows(1)%next\nend subroutine\n",
        ),
        (
            "blocks.f90",
            "subroutine s\n  if (a) then\n    b = 1\n  else if (c == 2) then\n  else\n    d = 3\n  end if\n  outer: do while (a)\n    if (b) exit outer\n  end do outer\n  do 10 i = 1, 3\n10 continue\n  select case (k)\n  case (1, 3:4)\n    e = 1\n  case default\n  end select\n  associate (q => r%s)\n  end associate\nend subroutine\n",
        ),
        (
            "values.f90",
            "subroutine s\n  a = -b**2 + 1.5e-3_rk .and. .not. c\n  d = [1, 2] // (/ 3, 4 /)\n  e = (1.0, 2.0)\n  f = [(g(i), i = 1, n)]\n  h = ck_'it''s' // \"x\"\n  j = k(1:, :, ::2)\n  l = .true. .eqv. m\nend subroutine\n",
        ),
        (
            "io.f90",
            "subroutine s\n  open(unit=u, file=name)\n  read(u, *, iostat=e) a(1), b\n  write(*, '(a)') trim(c)\n  print *, d\n  close(u)\n  allocate(f(n), stat=e)\n  deallocate(f)\n  stop 1\nend subroutine\n",
        ),
        (
            "old.f90",
            "integer function f(x)\n  dimension x(10)\n  external g\n  common /blk/ a, b(2)\n  data a, b(1) /1, 2*0/\n  parameter (n = 5)\n  save a\n  integer*4 i\n  character c*8\n  goto 20\n20 return\nend\n",
        ),
        (
            "lines.f90",
            "subroutine s\n  a = b + & ! more\n    & c\n  d = 1; e = 2\n  f = 'a&\n    &b'\nend subroutine\n",
        ),
        (
            "conditions.F90",
            "module m\n#define SIZE 3\n#ifdef WIDE\n  integer :: a\n#else\n  integer :: b\n#endif\ncontains\n  subroutine s\n#if defined(A)\n    call one\n#endif\n  end subroutine\nend module\n",
        ),
        (
            "reads.f90",
            "module m\n  integer, parameter :: LIMIT = 5, rk = 8\n  real(rk) :: a(limit)\ncontains\n  subroutine s(limit)\n    call run(limit)\n  end subroutine\n  subroutine t\n    character(len=limit) :: c\n    x = 1.0_rk * Limit\n  end subroutine\nend module\n",
        ),
        (
            "sql.f90",
            "subroutine s\n  call query('SELECT id FROM rows') ! 'SELECT id FROM none'\nend subroutine\n",
        ),
        ("main.f90", "x = 1\ncall run\nend\n"),
    ];

    const GIVEN_UP: &[&str] = &[
        "subroutine s\n  call\nend subroutine\n",
        "subroutine s\n  x = 1 +\nend subroutine\n",
        "subroutine s\n  x = f(1\nend subroutine\n",
        "subroutine s\n  if (a) then\nend subroutine\n",
        "subroutine s\n  end do\nend subroutine\n",
        "subroutine s\n  x = 'a\nend subroutine\n",
        "subroutine s\nend function\n",
        "module m\n  call run\nend module\n",
        "subroutine s\n  x y\nend subroutine\n",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in GIVEN_UP {
            if check("a.f90", source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"()[]'\";=<.,:-&!", check)
    }

    /// The calls of a source with their receivers: `row%next%load`.
    fn calls(path: &str, source: &str) -> Result<Vec<String>, String> {
        let parsed = read(path, source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
        Ok(parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| match &reference.qualifier {
                Some(receiver) => format!("{receiver}%{}", reference.name),
                None => reference.name.to_string(),
            })
            .collect())
    }

    /// Fixed form: comments in the first column, lines that go on in column 6, nothing behind
    /// column 72.
    #[test]
    fn fixed_form_is_read() -> Result<(), String> {
        for (source, expected) in [
            (
                "C     Opens it.\n      SUBROUTINE S(A,\n     1             B)\n*     none\n      CALL LOAD(A,\n     +          B)\n   10 CONTINUE\n      END\n",
                vec!["LOAD"],
            ),
            (
                "      PROGRAM P\n      X = 'A LONG TEXT THAT GOES ON BEHIND THE LAST COLUMN OF ITS CARD,\n     & AND ENDS'\n      CALL RUN\n      END\n",
                vec!["RUN"],
            ),
            (
                "      SUBROUTINE S\n      CALL RUN                                                          00000010\n      END\n",
                vec!["RUN"],
            ),
            (
                "      subroutine s\n      call run(one, two, three, four, five, six, seven, eight, nine, ten)\n      end\n",
                vec!["run"],
            ),
            (
                "subroutine s\n  call run(a, & \n    b)\nend subroutine\n",
                vec!["run"],
            ),
        ] {
            let found = calls("a.f", source)?;
            if found != expected {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// Forms that the grammar rejects still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for source in [
            "subroutine s\n  call load(a, *10)\n10 end subroutine\n",
            "subroutine s(a, *)\n  call load\nend subroutine\n",
            "subroutine s\n  allocate(type(row) :: a)\n  call load\nend subroutine\n",
            "subroutine s\n  a = [row :: b]\n  call load\nend subroutine\n",
            "subroutine s\n  call load\n  integer :: late\nend subroutine\n",
            "call load\n",
            "module m\n#define WRAP(a) a\n  type t\n  contains\n    procedure :: WRAP(b)\n  end type\ncontains\n  subroutine s\n    call load\n  end subroutine\nend module\n",
            "subroutine s\n  call load(a, &\n#ifdef B\n    b, &\n#endif\n    c)\nend subroutine\n",
            "#ifdef A\nsubroutine s(a)\n#else\nsubroutine s(b)\n#endif\n  call load\nend subroutine\n",
            "subroutine s\n  call load(&\n#include \"arguments.inc\"\n  )\nend subroutine\n",
        ] {
            let found = calls("a.F90", source)?;
            if found != ["load"] {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// A word of the language is a name where one stands.
    #[test]
    fn keywords_are_names() -> Result<(), String> {
        let source = "subroutine s\n  if = 1\n  end = if + do(2)\n  type = call%run()\n  data(1) = print(3)\nend subroutine\n";
        let found = calls("a.f90", source)?;
        if found == ["do", "call%run", "data", "print"] {
            Ok(())
        } else {
            Err(format!("{found:?}"))
        }
    }

    /// What binds a name to a type is a method, also where a macro wraps the procedure.
    #[test]
    fn wrapped_bindings_are_methods() -> Result<(), String> {
        let source = "module m\n#include \"wrap.inc\"\n  type t\n  contains\n    generic :: add => WRAP(add_one)\n    procedure :: WRAP(add_one)\n  end type\nend module\n";
        let parsed = read("a.F90", source.as_bytes()).ok_or("given up")?;
        let known: Vec<(&str, SymKind)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.kind()))
            .collect();
        let expected = [
            ("m", SymKind::Mod),
            ("t", SymKind::Struct),
            ("add", SymKind::Method),
            ("add_one", SymKind::Method),
        ];
        if known == expected {
            Ok(())
        } else {
            Err(format!("{known:?}"))
        }
    }

    /// Fortran sources of the repository's fixtures.
    #[test]
    fn repository_fixtures_match_engine() -> Result<(), String> {
        let mut pending = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")];
        let mut files: Vec<PathBuf> = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|extension| extension == "f90") {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err("no Fortran fixtures".to_owned());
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

    /// `READER_PROBE_ROOT=DIR cargo test --bins -- --ignored --nocapture fortran::differential_oracle::probe`
    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        for extension in ["f90", "F90", "f95", "f03", "f08", "f"] {
            probe(extension, check);
        }
    }
}
