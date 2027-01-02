//! Ruby values: what a method gives back by its last expression, and what a local, an instance
//! variable, an `attr_reader` and an RSpec `let` hold: `res = MockRequest.new(app).get("/")`.

mod checks;
mod documented;
mod handed;
mod lists;
mod made_classes;
mod operators;
mod written_code;

use self::documented::{Comments, Stated};
use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;

struct Words<'t> {
    words: TokenText<'t>,
    /// In the order of their start.
    blocks: Vec<Block>,
    /// The innermost block around each token.
    inside: Vec<Option<u32>>,
    /// `if`, `case`, loops and `begin` with their `end` and the innermost one around each token.
    branches: Branches,
    ends: Ends,
    /// The statements in the body of a block that mix a module in.
    mixins: FastMap<u32, Vec<usize>>,
    /// Where the file declares each constant first.
    constants: FastMap<&'t str, usize>,
    /// The first method of a block in no class.
    methods: FastMap<u32, u32>,
}

/// The methods of a class by its place and their name.
type Methods<'t> = FastMap<(Option<u32>, &'t str), Vec<usize>>;

/// The text in front of a variable in the name of a new method, the variable with its token, and
/// what changes it.
type MadeName<'t> = (&'t str, Option<(usize, &'t str)>, &'t str);

/// The heads of the methods by whether the class has them, that class and their name.
type Heads<'t> = FastMap<(bool, Option<u32>, &'t str), Name>;

/// No bracket closes this one.
const OPEN: u32 = u32::MAX;

/// Where the things of a file end, read once, so that no pass looks for an end per token.
#[derive(Default)]
struct Ends {
    /// The other bracket of a pair, `OPEN` without one.
    partners: Vec<u32>,
    /// The next line break or `;`.
    lines: Vec<u32>,
    /// The end of arguments without brackets that go on here, `OPEN` behind an open bracket.
    arguments: Vec<u32>,
    /// Words that `results` looks for in a method, in the order of the file.
    yields: Vec<usize>,
    returns: Vec<usize>,
    /// `ensure`, `rescue` and `else` at the start of a line.
    clauses: Vec<usize>,
}

/// Tokens of the arguments of one call that are counted, names of one receiver that are followed.
const LONGEST_CALL: usize = 1024;
const LONGEST_RECEIVER: usize = 64;
/// Modules that one class without a name mixes in, as far as they are kept.
const MOST_MIXINS: usize = 16;
/// Places of a file that make methods from a list, and the methods they make.
const MOST_LISTS: usize = 256;
const MOST_MADE: usize = 4096;
/// Blocks around a name whose objects are kept, names on the way to a class.
const MOST_LEVELS: usize = 8;
const MOST_NAMES: usize = 16;
/// Names of a constant that other files can read, as far as they are kept.
const MOST_LISTED: usize = 64;
/// Methods that one method hands its block to.
const MOST_USES: usize = 4;
/// A constant of another library with one of these names has it as its text: `Rack::GET`.
const HTTP_METHODS: [&str; 12] = [
    "CONNECT", "DELETE", "GET", "HEAD", "LINK", "OPTIONS", "PATCH", "POST", "PUT", "QUERY",
    "TRACE", "UNLINK",
];

/// Ways out of one method, and its `rescue` clauses, that are compared.
const MOST_RETURNS: usize = 256;
/// Values of one name in one scope: every use of the name looks at each of them.
const MOST_VALUES: usize = 1024;

/// A block of code: `describe Row do .. end`, `get("/") { .. }`.
struct Block {
    /// Its first and its last token.
    open: usize,
    close: usize,
    around: Option<u32>,
    object: Object,
    /// The innermost block up to this one that has its own object, and that makes a class.
    foreign: Option<u32>,
    class: Option<u32>,
    /// The innermost one that describes a constant.
    group: Option<u32>,
    /// The constant of `describe Row do`, which RSpec calls `described_class`.
    described: Option<String>,
}

/// On which object the names alone in a block are called.
enum Object {
    /// The one of the code around it: `rows.each do |row|`, `it "sells" do`.
    Same,
    /// `get "/" do`: the called method decides, here with what stands in front of it.
    Unknown(String),
    /// `Shop.new do`
    Made(String),
    /// `Class.new(Shop) do`, empty without a class above.
    Class(String),
}

/// Byte, scope and type of a value that a name is given.
type StatedType = (u32, Option<u32>, Name);

/// Statements that decide whether what stands in them runs.
#[derive(Default)]
struct Branches {
    /// The bytes of each `class << self`.
    of_class: Vec<std::ops::Range<usize>>,
    /// First and last token.
    ranges: Vec<(usize, usize)>,
    inside: Vec<Option<u32>>,
    /// The next `if` or `while` behind a statement, from each token on.
    modifiers: Vec<u32>,
}

/// What an `end` or a `}` closes: a block, or none for a hash and for `if .. end`.
enum Open {
    Brace(Option<u32>),
    Word(Option<u32>),
    /// `while x`, whose `do` opens nothing.
    Loop,
}

/// What the methods of a class write in one of its variables.
#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct Held {
    types: Vec<String>,
    /// Values that start with a parameter of a method.
    handed: Vec<String>,
    /// Some value has a type that the file does not tell.
    unsure: bool,
}

/// A method that a call makes, by the parts of its name.
struct Made<'t> {
    name: MadeName<'t>,
    /// The head in a text that the class runs.
    signature: Option<&'t str>,
    line: u32,
}

/// What a file made so far, held against its limits.
#[derive(Default)]
struct Making {
    lists: usize,
    made: usize,
    forwards: usize,
}

/// What the variable in the name of a new method runs over.
enum Values<'t> {
    Names(Vec<String>),
    /// A constant that the file does not declare.
    Constant(&'t str),
    /// The methods of the object at a token.
    Methods(usize),
    Unknown,
}

/// `target.methods`, `Row.public_instance_methods`
fn reflects(word: &str) -> bool {
    word == "methods" || word.ends_with("_methods")
}

/// The binding of a method with the uses of its block.
fn block_use(scope: Option<u32>, uses: &str, line: u32) -> Binding {
    Binding {
        scope,
        name: facts::RUBY_BLOCK_USE.into(),
        type_name: uses.into(),
        line,
        visibility: None,
        value_byte: NO_BYTE,
        declared: true,
    }
}

/// `Auth::Basic` of `class Auth::Basic`
fn written_name(symbol: &Symbol) -> &str {
    symbol
        .signature
        .split_whitespace()
        .nth(1)
        .filter(|written| written.ends_with(symbol.name.as_str()))
        .unwrap_or(symbol.name.as_str())
}

/// Methods of the language and of RSpec whose block stays on its object.
const SAME_OBJECT: [&str; 13] = [
    "expect",
    "receive",
    "to",
    "not_to",
    "proc",
    "lambda",
    "loop",
    "times",
    "synchronize",
    "at_exit",
    "catch",
    "tap",
    "then",
];

/// Words of the language that can also name a method.
const KEYWORDS: [&str; 35] = [
    "alias", "and", "begin", "break", "case", "class", "def", "defined?", "do", "else", "elsif",
    "end", "ensure", "false", "for", "if", "in", "module", "next", "nil", "not", "or", "redo",
    "rescue", "retry", "return", "self", "super", "then", "true", "undef", "unless", "until",
    "while", "yield",
];

/// Blocks of RSpec, Minitest and Test::Unit: their object is the test, never one of the project.
const TEST_GROUPS: [&str; 31] = [
    "describe",
    "context",
    "feature",
    "scenario",
    "it",
    "specify",
    "example",
    "test",
    "should",
    "setup",
    "teardown",
    "before",
    "after",
    "around",
    "let",
    "let!",
    "subject",
    "subject!",
    "its",
    "background",
    "given",
    "shared_examples",
    "shared_examples_for",
    "shared_context",
    "it_behaves_like",
    "include_examples",
    "include_context",
    "fit",
    "fdescribe",
    "xit",
    "xdescribe",
];

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.words
    }
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let mut comments = Comments::default();
    let typed = ["@param", "@return"]
        .iter()
        .any(|tag| memchr::memmem::find(source.as_bytes(), tag.as_bytes()).is_some());
    let tokens: Vec<Token> = Lexer::new_rb(source.as_bytes())
        .filter(|token| {
            let start = token.start as usize;
            let alone = || {
                let line = source
                    .get(..start)
                    .and_then(|text| text.rsplit('\n').next());
                line.is_some_and(|line| line.trim().is_empty())
            };
            if typed && token.kind == Tok::LineComment && alone() {
                let text = source.get(token.start as usize..token.end as usize);
                comments.add(token.line, text.unwrap_or_default());
            }
            !matches!(token.kind, Tok::LineComment | Tok::BlockComment)
        })
        .collect();
    let mut words = Words {
        words: TokenText::new(source, tokens),
        blocks: Vec::new(),
        inside: Vec::new(),
        branches: Branches::default(),
        ends: Ends::default(),
        mixins: FastMap::default(),
        constants: FastMap::default(),
        methods: FastMap::default(),
    };
    words.ends = words.find_ends();
    (words.blocks, words.inside, words.branches) = words.open_blocks();
    let scopes = Scopes::new(spans);
    let made = words.made_classes(&scopes, facts);
    words.methods = words.first_methods(&scopes, facts);
    words.mixins = words.block_mixins();
    for at in 0..words.tokens.len() {
        let name = words.at(at);
        if words.at(at + 1) == "="
            && !matches!(words.at(at + 2), "=" | "~" | ">")
            && name.starts_with(|ch: char| ch.is_ascii_uppercase())
            && words.starts_statement(at)
        {
            words.constants.entry(name).or_insert(at);
        }
    }
    for index in 0..words.blocks.len() {
        // Those around it are known by now.
        let around = words.blocks[index].around.map(|around| {
            let around = &words.blocks[around as usize];
            (around.foreign, around.class, around.group)
        });
        let (foreign, class, group) = around.unwrap_or_default();
        let own = u32::try_from(index).ok();
        words.blocks[index].group = group;
        words.blocks[index].described = words.group_class(index);
        if words.blocks[index].described.is_some() {
            words.blocks[index].group = own;
        }
        let object = words.object(index);
        let block = &mut words.blocks[index];
        block.foreign = match object {
            Object::Same => foreign,
            _ => own,
        };
        block.class = match object {
            Object::Class(_) => own,
            _ => class,
        };
        block.object = object;
    }
    // `module Shop # What the shop does ..`: the comment on the next line is no part of the head.
    for symbol in &mut facts.symbols {
        if let Some((head, _)) = symbol.signature.split_once(" # ")
            && !head.contains(['"', '\''])
        {
            symbol.signature = head.into();
        }
    }
    words.of_classes(spans, facts);
    words.hidden(&scopes, facts);
    words.calls(facts);
    words.name_lists(&scopes, facts);
    words.defined_methods(spans, &scopes, facts);
    words.aliases(&scopes, facts);
    words.block_uses(spans, facts);
    words.supers(&scopes, facts);
    words.symbols(&scopes, facts);
    words.mixins(&scopes, facts);
    words.receivers(&scopes, facts);
    words.bare_names(&scopes, facts);
    words.block_calls(spans, facts);
    words.other_names(facts);
    words.operators(&scopes, facts);
    let stated = words.documented(&comments, &scopes, facts);
    words.results(spans, facts, &stated);
    words.assignments(&scopes, facts, &stated);
    words.list_items(&scopes, facts, &stated);
    words.handed(&scopes, &made, facts);
}

/// Whether a path names a class; `#7` is the class without a name that the method 7 stands in.
fn is_constant(path: &str) -> bool {
    path.split("::")
        .all(|name| name.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '#'))
}

/// `Row` of `Row.new()`; the call or the value for anything else.
fn type_of(path: &str) -> String {
    // `Row.new.freeze` is the row.
    let mut path = path;
    while let Some(same) = ["freeze", "dup", "clone", "itself"]
        .iter()
        .find_map(|same| {
            path.trim_end_matches("()")
                .strip_suffix(*same)?
                .strip_suffix('.')
        })
    {
        path = same;
    }
    if let Some(class) = path
        .strip_suffix(".new()")
        .filter(|class| is_constant(class))
    {
        return class.to_owned();
    }
    if path.ends_with("()") {
        path.to_owned()
    } else {
        format!("{}{path}", facts::TYPEOF_PREFIX)
    }
}

impl<'t> Words<'t> {
    /// Every end of [`Ends`] in one pass forwards and one backwards.
    fn find_ends(&self) -> Ends {
        let count = self.tokens.len();
        let mut ends = Ends {
            partners: vec![OPEN; count],
            lines: vec![count as u32; count + 1],
            arguments: vec![count as u32; count + 1],
            ..Ends::default()
        };
        let mut open: Vec<usize> = Vec::new();
        for at in 0..count {
            match self.at(at) {
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    if let Some(start) = open.pop() {
                        ends.partners[start] = at as u32;
                        ends.partners[at] = start as u32;
                    }
                }
                "yield" => ends.yields.push(at),
                "return" => ends.returns.push(at),
                "ensure" | "rescue" | "else" if at > 0 && self.at(at - 1) == "\n" => {
                    ends.clauses.push(at);
                }
                _ => {}
            }
        }
        for at in (0..count).rev() {
            ends.lines[at] = match self.at(at) {
                "\n" | ";" => at as u32,
                _ => ends.lines[at + 1],
            };
            ends.arguments[at] = match self.at(at) {
                "do" => at as u32,
                _ if self.ends_statement(at) => at as u32,
                "(" | "[" | "{" => match ends.partners[at] {
                    OPEN => OPEN,
                    close => ends.arguments[close as usize + 1],
                },
                _ => ends.arguments[at + 1],
            };
        }
        ends
    }

    /// Index behind the bracket group that starts at `open`.
    fn behind(&self, open: usize) -> Option<usize> {
        let close = *self.ends.partners.get(open)?;
        (close != OPEN && close as usize > open).then_some(close as usize + 1)
    }

    /// Index of the bracket that `close` closes.
    fn before(&self, close: usize) -> Option<usize> {
        let open = *self.ends.partners.get(close)?;
        (open != OPEN && (open as usize) < close).then_some(open as usize)
    }

    fn line_end(&self, at: usize) -> usize {
        let count = self.tokens.len();
        self.ends.lines.get(at).map_or(count, |&end| end as usize)
    }

    /// The statements that mix a module in, by the block whose body they stand in.
    fn block_mixins(&self) -> FastMap<u32, Vec<usize>> {
        let mut mixins: FastMap<u32, Vec<usize>> = FastMap::default();
        for at in 0..self.tokens.len() {
            if matches!(self.at(at), "include" | "extend" | "prepend")
                && self.starts_statement(at)
                && let Some(block) = self.inside[at]
            {
                let known = mixins.entry(block).or_default();
                if known.len() < MOST_MIXINS {
                    known.push(at);
                }
            }
        }
        mixins
    }

    /// The part of `places` in `range`.
    fn between(places: &[usize], range: std::ops::Range<usize>) -> &[usize] {
        let from = places.partition_point(|&at| at < range.start);
        let to = places.partition_point(|&at| at < range.end);
        &places[from..to.max(from)]
    }

    fn ends_statement(&self, index: usize) -> bool {
        index >= self.tokens.len()
            || matches!(
                self.at(index),
                "\n" | ";" | "}" | ")" | "end" | "if" | "unless" | "rescue" | "while" | "until"
            )
    }

    fn starts_statement(&self, index: usize) -> bool {
        index == 0
            || matches!(
                self.at(index - 1),
                "\n" | ";" | "{" | "(" | "|" | "then" | "do" | "else" | "begin" | "ensure"
            )
    }

    /// The names and calls of the expression at `start` without arguments, if it is nothing but
    /// such a path, and the index behind it.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        let mut index = start;
        let mut path = String::new();
        if self.at(index) == ":" && self.at(index + 1) == ":" {
            index += 2;
        }
        loop {
            if !self.is_word(index) {
                return None;
            }
            let name = self.at(index);
            match name {
                "nil" | "true" | "false" | "not" | "if" | "unless" | "case" | "begin" | "while"
                | "lambda" | "proc" | "yield" | "super" | "return" | "raise" | "def" | "class"
                | "end"
                    if name != "class" || path.is_empty() =>
                {
                    return None;
                }
                "described_class" if path.is_empty() => path.push_str(self.described(index)?),
                _ => path.push_str(name),
            }
            index += 1;
            let class = is_constant(&path) && name.contains(|ch: char| ch.is_ascii_lowercase());
            if class && self.at(index) == "[" && self.joined(index - 1) {
                // `Headers["a" => 1]` makes one, as `Hash[..]` does.
                index = self.behind(index)?;
                path.push_str(".new()");
            } else if self.at(index) == "(" && self.joined(index - 1) {
                index = self.behind(index)?;
                path.push_str("()");
            } else if self.takes_arguments(index) {
                // `Row.new app, 1` takes the rest of the line.
                index = match self.ends.arguments[index] {
                    OPEN => return None,
                    end => end as usize,
                };
                path.push_str("()");
            } else if path.ends_with(".new") {
                path.push_str("()");
            }
            if self.at(index) == "{" && path.ends_with("()") {
                index = self.behind(index)?;
            }
            if self.at(index) == "do" {
                // The block runs to its `end`; nothing is read behind it.
                return Some((path, index));
            }
            let mut next = index;
            while self.at(next) == "\n" {
                next += 1;
            }
            if self.at(next) == "&" && self.at(next + 1) == "." {
                next += 1;
            }
            if self.at(next) == "." && self.at(next + 1) != "." {
                path.push('.');
                index = next + 1;
                while self.at(index) == "\n" {
                    index += 1;
                }
            } else if self.at(index) == ":" && self.at(index + 1) == ":" && self.is_word(index + 2)
            {
                path.push_str("::");
                index += 2;
            } else {
                return Some((path, index));
            }
        }
    }

    /// Whether an argument without brackets follows: `Row.new app`.
    fn takes_arguments(&self, index: usize) -> bool {
        if self.joined(index - 1) || self.ends_statement(index) {
            return false;
        }
        match self.tokens.get(index).map(|token| token.kind) {
            Some(Tok::Word) => !matches!(self.at(index), "and" | "or" | "do" | "then" | "in"),
            Some(Tok::Str | Tok::RawStr | Tok::Number) => true,
            // `:name`, `*rows`, `&block` and `[1]` stand apart from the name and before a word.
            _ => {
                matches!(self.at(index), ":" | "*" | "&" | "[" | "@" | "-")
                    && self.joined(index)
                    && self.at(index + 1) != "="
            }
        }
    }

    /// The type of a whole expression at `start`.
    fn value(&self, start: usize) -> Option<String> {
        let whole = |end: usize| self.ends_statement(end) || self.at(end) == "do";
        // `Class.new(Shop)` is a class as `Shop` is, not one of its objects.
        let made = self.new_class(start).map(|(class, end)| {
            let object = self.at(end.saturating_sub(1)) == "new"
                || self
                    .before(end.saturating_sub(1))
                    .is_some_and(|open| open > start + 3 && self.at(open - 1) == "new");
            match is_constant(&class) && !class.contains('#') && !object {
                true => (type_of(&class), end),
                false => (class, end),
            }
        });
        made.or_else(|| self.path(start).map(|(path, end)| (type_of(&path), end)))
            .filter(|&(_, end)| whole(end))
            .or_else(|| self.chosen(start).filter(|&(_, end)| whole(end)))
            .map(|(held, _)| held)
    }

    /// The block that starts at a token.
    fn block_at(&self, open: usize) -> Option<usize> {
        self.blocks
            .binary_search_by_key(&open, |block| block.open)
            .ok()
    }

    /// `Shop` of `Class.new(Shop)`, `Dsl&Rows` of `Class.new do extend Dsl; include Rows end`, and
    /// the index behind it. An object of the class counts as well: `Class.new(Shop).new(1)`.
    fn new_class(&self, start: usize) -> Option<(String, usize)> {
        if self.at(start) != "Class" || self.at(start + 1) != "." || self.at(start + 2) != "new" {
            return None;
        }
        let brackets = self.at(start + 3) == "(";
        let above = self
            .path(start + 3 + usize::from(brackets))
            .filter(|(path, _)| is_constant(path));
        let mut end = match (brackets, &above) {
            (true, _) => self.behind(start + 3)?,
            (false, Some((_, end))) => *end,
            (false, None) => start + 3,
        };
        let mut mixed = String::new();
        if let Some(index) = self.block_at(end) {
            mixed = self.mixed(index);
            end = self.blocks[index].close + 1;
        }
        if self.at(end) == "." && self.at(end + 1) == "new" {
            end += 2;
            if self.at(end) == "(" {
                end = self.behind(end)?;
            }
        }
        let class = match above {
            // Its own methods come before those of the class above.
            Some((path, _)) if mixed.starts_with('#') => {
                let own = mixed.split('&').next().unwrap_or_default();
                format!("{own}&{path}")
            }
            Some((path, _)) => path,
            None => mixed,
        };
        (!class.is_empty()).then_some((class, end))
    }

    /// What the class or the module of a block mixes in: `Dsl&Rows`.
    fn mixed_in(&self, index: usize) -> String {
        let mixed = self.mixed(index);
        match mixed.strip_prefix('#') {
            Some(rest) => rest.split_once('&').map_or("", |(_, rest)| rest).to_owned(),
            None => mixed,
        }
    }

    /// The same with the own methods of the block in front: `#7&Dsl&Rows`.
    fn mixed(&self, index: usize) -> String {
        let statements = u32::try_from(index)
            .ok()
            .and_then(|index| self.mixins.get(&index));
        let paths: Vec<String> = statements
            .into_iter()
            .flatten()
            .filter_map(|&at| self.path(at + 1 + usize::from(self.at(at + 1) == "(")))
            .map(|(path, _)| path)
            .filter(|path| is_constant(path))
            .collect();
        let own = u32::try_from(index)
            .ok()
            .and_then(|index| self.methods.get(&index));
        let own = own.map(|method| format!("#{method}"));
        own.into_iter().chain(paths).collect::<Vec<_>>().join("&")
    }

    /// The constant of `describe Shop::Row do`.
    fn group_class(&self, index: usize) -> Option<String> {
        let open = self.blocks[index].open;
        let (_, name) = self.callee(open)?;
        let first = name + 1 + usize::from(self.at(name + 1) == "(");
        (matches!(self.at(name), "describe" | "context" | "feature") && first < open)
            .then(|| self.path(first))
            .flatten()
            .map(|(path, _)| path)
            .filter(|path| is_constant(path))
    }

    /// What `described_class` is at a token.
    fn described(&self, at: usize) -> Option<&str> {
        let block = self.inside.get(at).copied().flatten()?;
        let group = self.blocks[block as usize].group?;
        self.blocks[group as usize].described.as_deref()
    }

    /// What a `let` or a `subject` holds: it is the same in its whole group.
    fn shared(&self, at: usize, name: &str, type_name: &str) -> Binding {
        let group = self.inside[at].map(|group| self.block_bytes(group));
        let line = self.inside[at].map_or(self.tokens[at].line, |group| {
            self.tokens[self.blocks[group as usize].open].line
        });
        Binding {
            scope: None,
            name: name.into(),
            type_name: type_name.into(),
            line,
            visibility: group,
            value_byte: self.tokens[at].start,
            declared: false,
        }
    }

    /// What `let(:row) { Row.new }` holds, if its block is nothing but that expression.
    fn held(&self, open: usize) -> Option<String> {
        let close = self.blocks[self.block_at(open)?].close;
        let first = (open + 1..close).find(|&first| self.at(first) != "\n")?;
        let (held, end) = match self.new_class(first) {
            Some(made) => made,
            None => self.path(first).map(|(path, end)| (type_of(&path), end))?,
        };
        // The block of a call ends the expression.
        let end = match self.at(end) {
            "do" => self.blocks[self.block_at(end)?].close + 1,
            _ => end,
        };
        (end..close).all(|at| self.at(at) == "\n").then_some(held)
    }

    /// Rails calls the public methods of a controller only: `private` alone, before a method or
    /// before names takes the others out.
    fn hidden(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut closed: FastSet<Option<u32>> = FastSet::default();
        // Made for the first `private :load`: most files have none.
        let mut methods: Option<Methods<'_>> = None;
        let mut read = 0;
        for at in 0..self.tokens.len() {
            let token = self.tokens[at];
            let scope = scopes.at(token.start as usize);
            let hides = match self.at(at) {
                "private" | "protected" => true,
                "public" => false,
                "def" => {
                    let method = scope.and_then(|scope| facts.symbols.get_mut(scope as usize));
                    if let Some(method) = method
                        && closed.contains(&method.parent)
                    {
                        method.flags &= !facts::FLAG_ENTRY;
                    }
                    continue;
                }
                _ => continue,
            };
            let before = at.checked_sub(1).map_or("", |at| self.at(at));
            if before == "." || before == ":" || at < read {
                continue;
            }
            // `private def load`, `private :load, :check`
            read = (at + 1..self.tokens.len())
                .find(|&next| self.tokens[next].line != token.line)
                .unwrap_or(self.tokens.len());
            let named: Vec<&str> = (at + 1..read)
                .map(|at| self.at(at).trim_start_matches(':'))
                .filter(|word| !word.trim_matches([';', '\n']).is_empty())
                .collect();
            if named.is_empty() {
                if hides {
                    closed.insert(scope);
                } else {
                    closed.remove(&scope);
                }
                continue;
            }
            if !hides {
                continue;
            }
            let methods = methods.get_or_insert_with(|| {
                let mut methods = Methods::default();
                for (index, symbol) in facts.symbols.iter().enumerate() {
                    let place = (symbol.parent, symbol.name.as_str());
                    methods.entry(place).or_default().push(index);
                }
                methods
            });
            for name in named {
                for &method in methods.get(&(scope, name)).into_iter().flatten() {
                    facts.symbols[method].flags &= !facts::FLAG_ENTRY;
                }
            }
        }
    }

    /// Calls as Ruby reads them: `row.etag = 1` calls `etag=`, `request.GET` is no constant, and
    /// a block or several `key => value` are no arguments of their own.
    fn calls(&self, facts: &mut Facts) {
        let mut setters = Vec::new();
        let mut made = Vec::new();
        for reference in &mut facts.refs {
            if !matches!(reference.kind, RefKind::Call | RefKind::Type) {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            if self.at(at) != reference.name.as_str() {
                continue;
            }
            // `described_class.new(1).sell`
            if let Some(receiver) = &reference.qualifier
                && let Some(rest) = receiver.strip_prefix("described_class")
                && !rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')
                && let Some(class) = self.described(at)
            {
                reference.qualifier = Some(format!("{class}{rest}").into());
            }
            // `new.merge!(items)` in a method of the class itself.
            if let Some(receiver) = &reference.qualifier
                && let Some(rest) = receiver.strip_prefix("new")
                && (rest.is_empty() || rest.starts_with(['.', '(']))
                && let Some(method) = reference.scope
                && let owner = facts.symbols[method as usize].owner
                && !owner.is_empty()
            {
                reference.qualifier = Some(format!("{owner}.{receiver}").into());
            }
            // `Shop::Row.new(1)` calls `Row`, as `Row(1)` and `new Row(1)` do elsewhere.
            if reference.name == "new"
                && let Some(class) = &reference.qualifier
                && is_constant(class)
                && at > 1
            {
                let class = class.to_string();
                let (space, name) = match class.rsplit_once("::") {
                    Some((space, name)) => (Some(space), name),
                    None => (None, class.as_str()),
                };
                if self.at(at - 2) == name || self.at(at - 2) == "described_class" {
                    made.push(self.tokens[at - 2].start);
                    reference.name = name.into();
                    reference.qualifier = space.map(Into::into);
                    reference.byte = self.tokens[at - 2].start;
                    if let Some(given) = self.given(at + 1) {
                        reference.arity = given;
                    }
                }
                continue;
            }
            // `FileList["a.rb"].size`: `Hash[..]` and its like make one.
            if let Some(receiver) = &reference.qualifier
                && let Some((class, rest)) = receiver.split_once('[')
                && is_constant(class)
                && class.contains(|ch: char| ch.is_ascii_lowercase())
                && let Some(end) = closing_bracket(rest)
            {
                reference.qualifier = Some(format!("{class}.new(){}", &rest[end..]).into());
            }
            // `Row.new.sell` without brackets makes a row as well.
            if let Some(receiver) = &reference.qualifier
                && (receiver.ends_with(".new") || receiver.contains(".new."))
            {
                let mut made = receiver.replace(".new.", ".new().");
                if made.ends_with(".new") {
                    made.push_str("()");
                }
                reference.qualifier = Some(made.into());
            }
            let dotted = at > 1 && self.at(at - 1) == "." && self.at(at - 2) != ".";
            if reference.kind == RefKind::Type {
                if dotted && let Some(receiver) = self.receiver(at - 1) {
                    reference.kind = RefKind::Call;
                    reference.qualifier = Some(receiver.into());
                    reference.arity = NO_ARITY;
                }
                continue;
            }
            if dotted && self.at(at + 1) == "=" && !matches!(self.at(at + 2), "=" | "~" | ">") {
                reference.name = format!("{}=", reference.name).into();
                reference.arity = 1;
                continue;
            }
            // `source.pos += 1` reads `pos` and calls `pos=`.
            let operator = match self.at(at + 1) {
                "+" | "-" | "*" | "/" | "%" if self.joined(at + 1) => 1,
                "|" | "&" | "<" if self.at(at + 2) == self.at(at + 1) => 2,
                _ => 0,
            };
            if dotted && operator > 0 && self.at(at + 1 + operator) == "=" {
                let mut setter = reference.clone();
                setter.name = format!("{}=", reference.name).into();
                setter.arity = 1;
                setters.push(setter);
            }
            // A call without brackets and arguments has none, whatever the readers say.
            if let Some(given) = self.given(at + 1)
                && (reference.arity != NO_ARITY || given == 0)
            {
                reference.arity = given;
            }
        }
        facts.refs.extend(setters);
        made.sort_unstable();
        facts.refs.retain(|reference| {
            reference.kind != RefKind::Type || made.binary_search(&reference.byte).is_err()
        });
    }

    /// A method named by a symbol: `row.send(:check)`, `method(:check)` and the callbacks of a class
    /// body, `before_action :login, if: :guest?`.
    fn symbols(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut read = 0;
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            let sends = matches!(word, "send" | "public_send" | "__send__" | "method")
                && self.at(at + 1) == "("
                && self.at(at + 2) == ":"
                && self.is_word(at + 3)
                && matches!(self.at(at + 4), ")" | ",");
            if sends {
                let dotted = at > 0 && self.at(at - 1) == ".";
                let receiver = if dotted {
                    match self.receiver(at - 1) {
                        Some("self") => None,
                        Some(receiver) => Some(receiver),
                        None => continue,
                    }
                } else {
                    None
                };
                let token = self.tokens[at + 3];
                let scope = scopes.at(token.start as usize);
                let mut call = value(self.at(at + 3), receiver, scope, token.line, token.start);
                call.kind = RefKind::Call;
                facts.refs.push(call);
                continue;
            }
            // `rows.map(&:name)` calls `name` on every row.
            if word == "&"
                && at > 0
                && matches!(self.at(at - 1), "(" | ",")
                && self.at(at + 1) == ":"
                && self.is_word(at + 2)
                && self.at(at + 3) == ")"
            {
                let token = self.tokens[at + 2];
                let scope = scopes.at(token.start as usize);
                let mut call = value(self.at(at + 2), Some("_1"), scope, token.line, token.start);
                call.kind = RefKind::Call;
                facts.refs.push(call);
                continue;
            }
            let callback = ["before_", "after_", "around_", "skip_"]
                .iter()
                .any(|prefix| word.starts_with(prefix))
                || matches!(
                    word,
                    "validate" | "rescue_from" | "helper_method" | "set_callback"
                );
            if !callback || !self.is_word(at) || !self.starts_statement(at) || at < read {
                continue;
            }
            let scope = scopes.at(self.tokens[at].start as usize);
            let in_body = scope.is_some_and(|scope| facts.symbols[scope as usize].kind().is_type());
            if !in_body {
                continue;
            }
            let mut index = at + 1;
            while index < self.tokens.len() && !matches!(self.at(index), ";" | "do" | "{") {
                if self.at(index) == "\n" && self.at(index - 1) != "," {
                    break;
                }
                // `:login` behind a space, not the end of `if:`.
                if self.at(index) == ":" && self.is_word(index + 1) && !self.joined(index - 1) {
                    let token = self.tokens[index + 1];
                    facts.refs.push(value(
                        self.at(index + 1),
                        None,
                        scope,
                        token.line,
                        token.start,
                    ));
                    index += 1;
                }
                index += 1;
            }
            read = index;
        }
    }

    /// `include Shop::Helpers`; a plain name comes from the parsers.
    fn mixins(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "include" | "extend" | "prepend") {
                continue;
            }
            if at > 1 && self.at(at - 1) == "." {
                self.mixed_into(at, scopes, facts);
                continue;
            }
            if !self.starts_statement(at) {
                continue;
            }
            let mut index = at + 1 + usize::from(self.at(at + 1) == "(");
            while let Some((path, end)) = self.path(index) {
                if !is_constant(&path) {
                    break;
                }
                if let Some((qualifier, name)) = path.rsplit_once("::") {
                    let token = self.tokens[end - 1];
                    let scope = scopes.at(self.tokens[at].start as usize);
                    let mut mixin = value(name, Some(qualifier), scope, token.line, token.start);
                    mixin.kind = RefKind::Implement;
                    facts.refs.push(mixin);
                }
                if self.at(end) != "," {
                    break;
                }
                index = end + 1;
            }
        }
    }

    /// `Shop::Row.include(Rows)`, and `config.include Rows` of `RSpec.configure do |config|`.
    fn mixed_into(&self, at: usize, scopes: &Scopes<'_>, facts: &mut Facts) {
        let first = at + 1 + usize::from(self.at(at + 1) == "(");
        let (Some(owner), Some((module, _))) = (self.receiver(at - 1), self.path(first)) else {
            return;
        };
        let token = self.tokens[at];
        if !is_constant(&module) {
            return;
        }
        if is_constant(owner) {
            let owner = format!("{}{owner}", facts::RUBY_MIXED_INTO);
            let mut mixin = value(&module, Some(owner.as_str()), None, token.line, token.start);
            mixin.kind = RefKind::Implement;
            facts.refs.push(mixin);
            return;
        }
        // `def self.included(base) base.extend(ClassMethods) end`: who takes the module gets both.
        let start = token.start as usize;
        if let Some(method) = scopes.at(start)
            && let hook = &facts.symbols[method as usize]
            && matches!(hook.name.as_str(), "included" | "prepended" | "extended")
            && hook.signature.contains(&format!("({owner})"))
            && let Some(class) = self.class_at(scopes, start, facts)
        {
            let (space, name) = match module.rsplit_once("::") {
                Some((space, name)) => (Some(space), name),
                None => (None, module.as_str()),
            };
            let mut mixin = value(name, space, Some(class), token.line, token.start);
            mixin.kind = RefKind::Implement;
            facts.refs.push(mixin);
            return;
        }
        let Some(block) = self.inside[at].map(|block| &self.blocks[block as usize]) else {
            return;
        };
        let configures = self
            .callee(block.open)
            .is_some_and(|(_, name)| self.at(name) == "configure");
        if configures && self.at(block.open + 1) == "|" && self.at(block.open + 2) == owner {
            facts.bindings.push(Binding {
                scope: None,
                name: format!("{}{module}", facts::RUBY_TEST_HELPER).into(),
                type_name: String::new().into(),
                line: token.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
    }

    /// `template.result(x)` where `template` is no local calls the method `template`.
    fn receivers(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut locals: FastSet<(Option<u32>, &str)> = FastSet::default();
        let mut heads: Vec<(Option<u32>, usize)> = Vec::new();
        for at in 0..self.tokens.len() {
            if !self.is_word(at)
                || !self
                    .at(at)
                    .starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
            {
                continue;
            }
            let before = at.checked_sub(1).map_or("\n", |before| self.at(before));
            let next = self.at(at + 1);
            let scope = scopes.at(self.tokens[at].start as usize);
            let call =
                next == "." && self.at(at + 2) != "." || next == "&" && self.at(at + 2) == ".";
            if call {
                if !matches!(before, "." | ":" | "self") && self.at(at) != "self" {
                    heads.push((scope, at));
                }
            } else if matches!(
                before,
                "|" | "," | "(" | "*" | "&" | "for" | "=" | "\n" | ";" | "def"
            ) || next == "="
                || matches!(next, "," | "|" | ")")
            {
                // Assigned, a parameter, or at least written like one.
                locals.insert((scope, self.at(at)));
            }
        }
        let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        for (scope, at) in heads {
            let token = self.tokens[at];
            if !locals.contains(&(scope, self.at(at))) && !known.contains(&token.start) {
                facts
                    .refs
                    .push(value(self.at(at), None, scope, token.line, token.start));
            }
        }
    }

    /// `define_method(:open) { .. }` and `define_singleton_method(:open)` declare a method, in
    /// `%i[get put].each do |verb| define_method(verb)` one for each name.
    fn defined_methods(&self, spans: &Spans, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut making = Making::default();
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "define_method" | "define_singleton_method")
                || at > 0 && self.at(at - 1) == "."
            {
                continue;
            }
            let name = at + 1 + usize::from(self.at(at + 1) == "(");
            let Some(name) = self.made_name(name) else {
                continue;
            };
            let line = self.tokens[at].line;
            let made = Made {
                name,
                signature: None,
                line,
            };
            self.make(at, made, (spans, scopes), &mut making, facts);
        }
        self.written_methods(spans, scopes, &mut making, facts);
    }

    /// Declares a method, or one for each name that the variable of its name runs over.
    fn make(
        &self,
        at: usize,
        made: Made<'_>,
        (spans, scopes): (&Spans, &Scopes<'_>),
        making: &mut Making,
        facts: &mut Facts,
    ) {
        let (before, variable, behind) = made.name;
        let start = self.tokens[at].start as usize;
        let in_method = scopes
            .at(start)
            .is_some_and(|scope| facts.symbols[scope as usize].kind().is_callable());
        making.lists += usize::from(variable.is_some());
        if variable.is_some() && (making.lists > MOST_LISTS || making.made >= MOST_MADE) {
            return;
        }
        let parent = self.class_at(scopes, start, facts);
        let mut symbol = line_symbol(self.text, SymKind::Method, "", start, made.line, '#');
        if let Some(signature) = made.signature {
            symbol.signature = signature.into();
        }
        symbol.exported = true;
        symbol.parent = parent;
        if let Some(parent) = parent {
            symbol.owner = facts.symbols[parent as usize].name;
        }
        let block = match made.signature {
            Some(_) => String::new(),
            None => self.made_block(at),
        };
        let change = variable.map_or("", |(_, change)| change);
        let how = facts::RubyMade {
            before,
            behind,
            change,
            block: &block,
            signature: symbol.signature.as_str(),
        };
        let values = match variable {
            None => Values::Names(vec![before.to_owned()]),
            Some((variable, _)) => self.values_of(variable, at, in_method),
        };
        let mut names = match values {
            Values::Names(names) if variable.is_none() => names,
            Values::Names(names) => names.iter().filter_map(|name| how.name(name)).collect(),
            Values::Constant(path) => {
                facts.bindings.push(Binding {
                    scope: parent,
                    name: format!("{}{path}", facts::RUBY_MADE).into(),
                    type_name: how.text().into(),
                    line: symbol.line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
                return;
            }
            Values::Methods(object) => {
                making.forwards += 1;
                if making.forwards > MOST_USES {
                    return;
                }
                for class in self.classes_of(object, spans) {
                    facts.bindings.push(Binding {
                        scope: parent,
                        name: format!("{}{class}", facts::RUBY_FORWARD).into(),
                        type_name: String::new().into(),
                        line: symbol.line,
                        visibility: None,
                        value_byte: NO_BYTE,
                        declared: true,
                    });
                }
                return;
            }
            Values::Unknown => return,
        };
        names.sort_unstable();
        names.dedup();
        names.truncate(MOST_MADE);
        making.made += names.len();
        for name in names {
            if !block.is_empty() {
                let scope = u32::try_from(facts.symbols.len()).ok();
                facts.bindings.push(block_use(scope, &block, symbol.line));
            }
            facts.symbols.push(Symbol {
                signature: how.signature_of(&name).into(),
                name: name.into(),
                ..symbol.clone()
            });
        }
    }

    /// The name of a new method: its text, or the text around a variable and what changes it:
    /// `:open`, `name.downcase`, `"#{name}="`.
    fn made_name(&self, at: usize) -> Option<MadeName<'_>> {
        if let Some(name) = self.literal(at) {
            return Some((name, None, ""));
        }
        let variable = |at: usize| {
            let changed = self.at(at + 1) == "." && self.is_word(at + 2);
            let change = if changed { self.at(at + 2) } else { "" };
            self.is_word(at)
                .then_some((at, change, at + 1 + 2 * usize::from(changed)))
        };
        if let Some((at, change, _)) = variable(at) {
            return Some(("", Some((at, change)), ""));
        }
        let text = self.at(at);
        let before = text
            .strip_prefix(':')
            .unwrap_or(text)
            .strip_prefix('"')?
            .strip_suffix("#{")?;
        let (at, change, end) = variable(at + 1)?;
        let behind = self.at(end).strip_prefix('}')?.strip_suffix('"')?;
        (!before.contains("#{")).then_some((before, Some((at, change)), behind))
    }

    /// `:open`, `"open"`, `:open=` and the key of `open: 1`.
    fn literal(&self, at: usize) -> Option<&str> {
        if self.at(at) == ":" && self.is_word(at + 1) && self.joined(at) {
            return Some(self.at(at + 1));
        }
        if self.is_word(at) {
            let key = self.at(at + 1) == ":" && self.joined(at) && self.at(at + 2) != ":";
            return key.then(|| self.at(at));
        }
        let text = self.at(at);
        let name = text.strip_prefix(':').unwrap_or(text);
        let name = match name.strip_prefix(['"', '\'']) {
            Some(quoted) => quoted.strip_suffix(['"', '\''])?,
            None if text.starts_with(':') => name,
            None => return None,
        };
        (!name.is_empty() && !name.contains(['#', '\\', ' '])).then_some(name)
    }

    /// What the variable of the block or the method around `at` runs over.
    fn values_of(&self, variable: usize, at: usize, in_method: bool) -> Values<'_> {
        let given = |name: &str| match in_method {
            true => Values::Names(self.given_names(name, at)),
            false => Values::Unknown,
        };
        let name = self.at(variable);
        let mut around = self.inside[at];
        while let Some(index) = around {
            let block = &self.blocks[index as usize];
            around = block.around;
            if self.at(block.open + 1) != "|" || self.at(block.open + 2) != name {
                continue;
            }
            let Some(list) = block.open.checked_sub(3) else {
                return Values::Unknown;
            };
            if !matches!(self.at(list + 2), "each" | "each_key") || self.at(list + 1) != "." {
                return Values::Unknown;
            }
            let first = match self.at(list) {
                // `target.methods(false)`, `(target.methods - other)`
                ")" => self.receiver_start(list + 1).or_else(|| self.before(list)),
                "]" | "}" => self.before(list),
                _ if self.is_word(list) => self.receiver_start(list + 1),
                _ => return Values::Names(self.listed(list)),
            };
            let Some(first) = first else {
                return Values::Unknown;
            };
            // `(target.methods - Object.instance_methods).each`
            let reflected = (first + 2..=list)
                .take(LONGEST_CALL)
                .find(|&at| reflects(self.at(at)) && self.at(at - 1) == ".");
            if let Some(methods) = reflected {
                return Values::Methods(methods - 2);
            }
            if matches!(self.at(list), "]" | "}") {
                return Values::Names(self.listed(first));
            }
            let path =
                &self.text[self.tokens[first].start as usize..self.tokens[list].end as usize];
            if !is_constant(path) {
                return match first == list {
                    true => given(path),
                    false => Values::Unknown,
                };
            }
            // `NAMES = %i[get put].freeze`
            let value = self.constants.get(path);
            return value.map_or(Values::Constant(path), |&value| {
                Values::Names(self.listed(value + 2))
            });
        }
        given(name)
    }

    /// The constants with a list of names, which methods of other files run over.
    fn name_lists(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut places: Vec<usize> = self.constants.values().copied().collect();
        places.sort_unstable();
        for at in places {
            let name = self.at(at);
            let names = self.listed(at + 2);
            let plain = |name: &String| {
                name.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '?' | '!' | '='))
            };
            if names.is_empty() || names.len() > MOST_LISTED || !names.iter().all(plain) {
                continue;
            }
            let mut path = name.to_owned();
            let mut around = scopes.at(self.tokens[at].start as usize);
            while let Some(scope) = around {
                let symbol = &facts.symbols[scope as usize];
                if symbol.kind().is_type() {
                    path = format!("{}::{path}", written_name(symbol));
                }
                around = symbol.parent;
            }
            facts.bindings.push(Binding {
                scope: None,
                name: format!("{}{path}", facts::RUBY_NAME_LIST).into(),
                type_name: names.join(" ").into(),
                line: self.tokens[at].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
    }

    /// The text of a constant in a list: `QUERY = "QUERY"` of the file, or the name of a method of
    /// HTTP.
    fn constant_text(&self, at: usize) -> Option<&str> {
        let mut last = at;
        while self.at(last + 1) == ":" && self.at(last + 2) == ":" && self.is_word(last + 3) {
            last += 3;
        }
        let name = self.at(last);
        if last == at {
            return self.literal(self.constants.get(name)? + 2);
        }
        HTTP_METHODS.contains(&name).then_some(name)
    }

    /// Methods in `class << self` belong to the class, as those of `def self.open` do; their head
    /// tells it.
    fn of_classes(&self, spans: &Spans, facts: &mut Facts) {
        for (symbol, &(start, _)) in facts.symbols.iter_mut().zip(spans) {
            if symbol.kind().is_callable()
                && self.is_of_class(start)
                && let Some(head) = symbol.signature.strip_prefix("def ")
                && !head.starts_with("self.")
            {
                symbol.signature = format!("def self.{head}").into();
            }
        }
    }

    fn is_of_class(&self, byte: usize) -> bool {
        let ranges = &self.branches.of_class;
        let behind = ranges.partition_point(|range| range.start <= byte);
        behind > 0 && ranges[behind - 1].contains(&byte)
    }

    /// `alias rows cells` and `alias_method :rows, :cells`: a second name, which takes what the
    /// first one takes.
    fn aliases(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        // The heads of the methods, made for the first alias.
        let mut heads: Option<Heads<'_>> = None;
        for at in 0..self.tokens.len() {
            let statement = self.at(at) == "alias";
            if !statement && self.at(at) != "alias_method"
                || !self.is_keyword(at)
                || !self.starts_statement(at)
            {
                continue;
            }
            // `rows`, `:rows`, `:[]=`
            let named = |at: usize| {
                let symbol = self.at(at) == ":" && self.is_word(at + 1);
                let name = self.at(at + usize::from(symbol));
                let name = name.strip_prefix(':').unwrap_or(name);
                let plain = !name.is_empty() && !name.starts_with(['$', '"', '\'', '\n', ',']);
                plain.then_some((name, at + 1 + usize::from(symbol)))
            };
            let first = at + 1 + usize::from(!statement && self.at(at + 1) == "(");
            let Some((name, end)) = named(first) else {
                continue;
            };
            let second = end + usize::from(!statement && self.at(end) == ",");
            let Some((old, _)) = named(second) else {
                continue;
            };
            let token = self.tokens[at];
            let start = token.start as usize;
            let Some(parent) = self.class_at(scopes, start, facts) else {
                continue;
            };
            let mut symbol = line_symbol(self.text, SymKind::Method, name, start, token.line, '#');
            let heads = heads.get_or_insert_with(|| {
                let methods = facts.symbols.iter();
                let methods = methods.filter(|symbol| symbol.kind().is_callable());
                methods
                    .map(|method| {
                        let own = method.signature.starts_with("def self.");
                        ((own, method.parent, method.name.as_str()), method.signature)
                    })
                    .collect()
            });
            let own = if self.is_of_class(start) { "self." } else { "" };
            let head = heads.get(&(own == "self.", Some(parent), old));
            if let Some(head) = head.and_then(|signature| {
                let head = signature.as_str().strip_prefix("def ")?;
                let rest = head.strip_prefix("self.").unwrap_or(head);
                Some(format!("def {own}{name}{}", rest.strip_prefix(old)?))
            }) {
                symbol.signature = head.into();
            } else if !own.is_empty() {
                symbol.signature = format!("def {own}{name}(\u{2026})").into();
            }
            symbol.exported = true;
            symbol.parent = Some(parent);
            symbol.owner = facts.symbols[parent as usize].name;
            let scope = u32::try_from(facts.symbols.len()).ok();
            // What the first one does with a block, this one does.
            facts.bindings.push(block_use(scope, old, token.line));
            facts.symbols.push(symbol);
            let place = self.tokens[second];
            let mut call = value(old, None, scope, place.line, place.start);
            call.kind = RefKind::Call;
            facts.refs.push(call);
        }
    }

    /// What each method with a block does with it: the methods that take it from there.
    fn block_uses(&self, spans: &Spans, facts: &mut Facts) {
        for (index, &(start, end)) in spans.iter().enumerate() {
            let Some(symbol) = facts.symbols.get(index) else {
                break;
            };
            if !symbol.kind().is_callable() {
                continue;
            }
            let from = self
                .tokens
                .partition_point(|token| (token.start as usize) < start);
            let to = self
                .tokens
                .partition_point(|token| (token.end as usize) <= end);
            let open = from + if self.at(from + 2) == "." { 4 } else { 2 };
            if self.at(from) != "def" || self.at(open) != "(" {
                continue;
            }
            let Some(body) = self.behind(open) else {
                continue;
            };
            let uses = self.uses_of_block(open + 1..body - 1, body..to);
            if !uses.is_empty() {
                let scope = u32::try_from(index).ok();
                facts.bindings.push(block_use(scope, &uses, symbol.line));
            }
        }
    }

    /// The same for the block of `define_method(name) do |path, &block|`.
    fn made_block(&self, at: usize) -> String {
        let end = self.line_end(at);
        let open = (at..end)
            .take(LONGEST_CALL)
            .find(|&open| self.block_at(open).is_some());
        let Some(block) = open.and_then(|open| self.block_at(open)) else {
            return String::new();
        };
        let (open, close) = (self.blocks[block].open, self.blocks[block].close);
        if self.at(open + 1) != "|" {
            return String::new();
        }
        let mut parameters = (open + 2..close).take(LONGEST_CALL);
        let Some(body) = parameters.find(|&end| self.at(end) == "|") else {
            return String::new();
        };
        self.uses_of_block(open + 2..body, body + 1..close)
    }

    /// `route` and `Endpoint.new` of `def get(path, &block) route(path, &block) .. end`: who takes
    /// the block of the parameters in the body. `&` alone hands on the block without a name.
    fn uses_of_block(
        &self,
        parameters: std::ops::Range<usize>,
        body: std::ops::Range<usize>,
    ) -> String {
        let mut names: Vec<&str> = Vec::new();
        let mut unnamed = false;
        for at in parameters.take(LONGEST_CALL) {
            let next = self.at(at + 1);
            if self.at(at) == "&" {
                unnamed |= !self.is_word(at + 1);
                names.extend(self.is_word(at + 1).then_some(next));
            } else if self.is_word(at)
                && matches!(next, "," | ")" | "|" | "=" | "\n")
                && names.len() < MOST_NAMES
            {
                // `def nest(block) instance_eval(&block) end`
                let name = self.at(at);
                let taken = body.clone().take(LONGEST_CALL).any(|at| {
                    self.at(at) == name
                        && (self.at(at - 1) == "&"
                            || self.at(at - 1) == ","
                                && self.call_around(at).as_deref() == Some("define_method"))
                });
                names.extend(taken.then_some(name));
            }
        }
        if names.is_empty() && !unnamed {
            return String::new();
        }
        let mut uses: Vec<String> = Vec::new();
        for at in body.take(LONGEST_CALL * 4) {
            let named = names.contains(&self.at(at)) && !matches!(self.at(at - 1), "." | ":");
            let bare = unnamed
                && self.at(at) == "&"
                && matches!(self.at(at + 1), ")" | "\n")
                && self.at(at - 1) != "&";
            if !(named || bare) || self.at(at + 1) == "=" {
                continue;
            }
            if let Some(callee) = self.call_around(at)
                && !uses.contains(&callee)
            {
                uses.push(callee);
            }
        }
        uses.sort_by_key(|callee| !facts::RUBY_RUNS.iter().any(|runs| callee.ends_with(*runs)));
        uses.truncate(MOST_USES);
        uses.join(" ")
    }

    /// The call whose arguments hold a token: `self.class.new` of `self.class.new(1, &block)`.
    fn call_around(&self, at: usize) -> Option<String> {
        let mut first = at;
        for _ in 0..LONGEST_RECEIVER {
            let mut before = first.checked_sub(1)?;
            // The arguments go on behind the end of a line.
            while before > 0
                && self.at(before) == "\n"
                && matches!(self.at(before - 1), "\n" | "," | "(")
            {
                before -= 1;
            }
            match self.at(before) {
                "(" => {
                    let start = self.receiver_start(before)?;
                    return self.path_text(start, before);
                }
                ")" | "]" | "}" => first = self.before(before)?,
                _ if self.starts_statement(first) && before + 1 == first
                    || self.at(before) == "=" =>
                {
                    // `define_method :open, block`
                    let mut end = first;
                    while self.is_word(end) && self.at(end + 1) == "." && self.is_word(end + 2) {
                        end += 2;
                    }
                    let called = end < at && !KEYWORDS.contains(&self.at(first));
                    return called.then(|| self.path_text(first, end + 1)).flatten();
                }
                _ => first = before,
            }
        }
        None
    }

    /// `foo().bar` of `foo(1)&.bar`, nothing for more than names and calls.
    fn path_text(&self, start: usize, end: usize) -> Option<String> {
        let mut path = String::new();
        let mut at = start;
        while at < end {
            match self.at(at) {
                "(" => {
                    path.push_str("()");
                    at = self.behind(at)?;
                    continue;
                }
                "&" | "\n" => {}
                text @ ("." | ":") => path.push_str(text),
                text if self.is_word(at) => path.push_str(text),
                _ => return None,
            }
            at += 1;
        }
        (!path.is_empty()).then_some(path)
    }

    /// The classes that the file gives to the name at `object`: over the variables, the parameters
    /// and the results of its methods.
    fn classes_of(&self, object: usize, spans: &Spans) -> Vec<String> {
        let mut classes: Vec<String> = Vec::new();
        if !self.is_word(object) || self.at(object) == "self" {
            return classes;
        }
        let mut names: Vec<&str> = Vec::new();
        let path = self.receiver(object + 1).unwrap_or_default();
        if is_constant(path) {
            classes.push(path.to_owned());
            return classes;
        }
        if path.trim_start_matches("self.").contains('.') {
            return classes;
        }
        names.push(self.at(object).trim_start_matches('@'));
        let mut next = 0;
        while let Some(&name) = names.get(next)
            && next < MOST_NAMES
        {
            next += 1;
            for value in self.values_given(name, spans) {
                self.follow(value, &mut names, &mut classes);
            }
        }
        classes.truncate(MOST_USES);
        classes
    }

    /// Where the file says what `name` is: assigned, given as an argument, or the last statement of
    /// the method `name`.
    fn values_given(&self, name: &str, spans: &Spans) -> Vec<usize> {
        let mut values = Vec::new();
        let mut taken = 0;
        for at in 0..self.tokens.len() {
            if self.at(at) == "def" && self.is_keyword(at) {
                let method = at + if self.at(at + 2) == "." { 3 } else { 1 };
                if self.at(method) == name {
                    values.extend(self.last_statement(at, spans));
                }
                let place = (self.at(method + 1) == "(" && taken < MOST_NAMES)
                    .then(|| self.argument_place(method + 1, name))
                    .flatten();
                if let Some(place) = place {
                    taken += 1;
                    let calls = (0..self.tokens.len()).filter(|&call| {
                        self.at(call) == self.at(method)
                            && call != method
                            && self.at(call + 1) == "("
                    });
                    values.extend(
                        calls
                            .take(MOST_NAMES)
                            .filter_map(|call| self.argument(call + 1, place)),
                    );
                }
                continue;
            }
            let own = self.at(at).trim_start_matches('@') == name && self.is_word(at);
            if !own || at > 0 && self.at(at - 1) == "." && self.at(at.saturating_sub(2)) != "self" {
                continue;
            }
            if self.at(at + 1) == "=" && !matches!(self.at(at + 2), "=" | "~" | ">") {
                values.push(at + 2);
            } else if self.at(at + 1) == "|" && self.at(at + 2) == "|" && self.at(at + 3) == "=" {
                values.push(at + 4);
            }
        }
        values.truncate(MOST_LISTS);
        values
    }

    /// The place of a parameter among those of the bracket at `open`.
    fn argument_place(&self, open: usize, name: &str) -> Option<usize> {
        let close = self.behind(open)? - 1;
        let mut place = 0;
        for at in (open + 1..close).take(LONGEST_CALL) {
            match self.at(at) {
                "," => place += 1,
                word if word == name && matches!(self.at(at - 1), "(" | "," | "\n") => {
                    return Some(place);
                }
                _ => {}
            }
        }
        None
    }

    /// The start of an argument in the bracket at `open`.
    fn argument(&self, open: usize, place: usize) -> Option<usize> {
        let close = self.behind(open)? - 1;
        let (mut at, mut left) = (open + 1, place);
        while at < close && left > 0 {
            match self.at(at) {
                "(" | "[" | "{" => {
                    at = self.behind(at)?;
                    continue;
                }
                "," => left -= 1,
                _ => {}
            }
            at += 1;
        }
        (left == 0 && at < close).then_some(at)
    }

    /// The value of the last statement of the method at `def`.
    fn last_statement(&self, def: usize, spans: &Spans) -> Option<usize> {
        let start = self.tokens[def].start as usize;
        let &(_, end) = spans.iter().find(|&&(other, _)| other == start)?;
        let to = self
            .tokens
            .partition_point(|token| (token.end as usize) <= end);
        self.ending(def, to).map(|(_, start, _)| start)
    }

    /// Reads an expression for the classes and the names it can be: both sides of `a ? b : c` and
    /// of `a || b`, and the class above `Class.new(b)`.
    fn follow<'w>(&'w self, start: usize, names: &mut Vec<&'w str>, classes: &mut Vec<String>) {
        let start = (start..self.tokens.len())
            .find(|&at| self.at(at) != "\n")
            .unwrap_or(start);
        let mut arms = vec![start];
        let mut at = start;
        for _ in 0..LONGEST_CALL {
            if self.ends_statement(at) || self.at(at) == "," {
                break;
            }
            at = match self.at(at) {
                "(" | "[" | "{" => match self.behind(at) {
                    Some(behind) => behind,
                    None => break,
                },
                "?" => {
                    arms = vec![at + 1];
                    at + 1
                }
                ":" if self.at(at + 1) == ":" => at + 3,
                ":" if !self.joined(at) => {
                    arms.push(at + 1);
                    at + 1
                }
                "|" if self.at(at + 1) == "|" => {
                    arms.push(at + 2);
                    at + 2
                }
                _ => at + 1,
            };
        }
        for arm in arms {
            let made = self.at(arm) == "Class"
                && self.at(arm + 1) == "."
                && self.at(arm + 2) == "new"
                && self.at(arm + 3) == "(";
            let arm = arm + if made { 4 } else { 0 };
            let Some((path, _)) = self.path(arm) else {
                continue;
            };
            if is_constant(&path) {
                if !classes.contains(&path) {
                    classes.push(path);
                }
                continue;
            }
            // `self.target`, `@target`, `target()`
            let word = if self.at(arm) == "self" && self.at(arm + 1) == "." {
                arm + 2
            } else {
                arm
            };
            let name = self.at(word).trim_start_matches('@');
            let alone = !path.trim_start_matches("self.").contains('.');
            if alone && !names.contains(&name) {
                names.push(name);
            }
        }
    }

    /// `%i[get put]`, `[:get, "put"]`, `{ get: 1, put: 2 }`
    fn listed(&self, start: usize) -> Vec<String> {
        let first = self.at(start);
        if let Some(words) = first
            .strip_prefix("%i")
            .or_else(|| first.strip_prefix("%w"))
        {
            let mut words = words.chars();
            words.next();
            words.next_back();
            let words = words.as_str().split_whitespace();
            return words.map(str::to_owned).collect();
        }
        let Some(end) = matches!(first, "[" | "{")
            .then(|| self.behind(start))
            .flatten()
        else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut constants = 0;
        let mut item = start + 1;
        while item < end {
            if self.at(item) == "\n" {
                item += 1;
                continue;
            }
            let constant = self
                .at(item)
                .starts_with(|ch: char| ch.is_ascii_uppercase());
            constants += usize::from(constant);
            let name = match self.literal(item) {
                None if constant && constants <= MOST_LISTED => self.constant_text(item),
                name => name,
            };
            names.extend(name.map(str::to_owned));
            while item < end && self.at(item) != "," {
                item = match self.at(item) {
                    "(" | "[" | "{" => self.behind(item).unwrap_or(end),
                    _ => item + 1,
                };
            }
            item += 1;
        }
        names
    }

    /// What the statements of the file give the parameter `name` of the method around `at`:
    /// `flag :open, :closed` for `def self.flag(*keys)`.
    fn given_names(&self, name: &str, at: usize) -> Vec<String> {
        let Some(def) = (0..at)
            .rev()
            .find(|&def| self.at(def) == "def" && self.is_keyword(def))
        else {
            return Vec::new();
        };
        let method = def + if self.at(def + 2) == "." { 3 } else { 1 };
        let all = self.at(method + 2) == "*";
        if self.at(method + 1) != "(" || self.at(method + 2 + usize::from(all)) != name {
            return Vec::new();
        }
        let mut names = Vec::new();
        for call in 0..self.tokens.len() {
            if self.at(call) != self.at(method) || !self.starts_statement(call) {
                continue;
            }
            let mut item = call + 1 + usize::from(self.at(call + 1) == "(");
            // A key is no name of the list.
            while !self.is_word(item)
                && let Some(name) = self.literal(item)
            {
                names.push(name.to_owned());
                item += 1 + usize::from(self.at(item) == ":");
                if !all || self.at(item) != "," {
                    break;
                }
                item += 1;
                while self.at(item) == "\n" {
                    item += 1;
                }
            }
        }
        names
    }

    /// `super` calls the method of the same name above.
    fn supers(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if self.at(at) != "super"
                || at > 0 && matches!(self.at(at - 1), "." | ":")
                || self.at(at + 1) == ":" && self.joined(at)
            {
                continue;
            }
            let token = self.tokens[at];
            let Some(scope) = scopes.at(token.start as usize) else {
                continue;
            };
            let method = &facts.symbols[scope as usize];
            if !method.kind().is_callable() {
                continue;
            }
            let mut call = value(
                method.name.as_str(),
                Some("super"),
                Some(scope),
                token.line,
                token.start,
            );
            call.kind = RefKind::Call;
            facts.refs.push(call);
        }
    }

    /// The text of the expression that ends in front of the dot at `dot`.
    fn receiver(&self, dot: usize) -> Option<&str> {
        let first = self.receiver_start(dot)?;
        let (from, to) = (self.tokens[first].start, self.tokens[dot - 1].end);
        Some(&self.text[from as usize..to as usize])
    }

    fn receiver_start(&self, dot: usize) -> Option<usize> {
        let mut first = dot;
        for _ in 0..LONGEST_RECEIVER {
            let mut at = first.checked_sub(1)?;
            // `rows(1)[2](3)`; code that is cut has them without an end.
            for _ in 0..LONGEST_RECEIVER {
                if !matches!(self.at(at), ")" | "]") {
                    break;
                }
                at = self.before(at)?.checked_sub(1)?;
            }
            if !self.is_word(at) {
                return None;
            }
            first = at;
            if at > 1 && self.at(at - 1) == "." {
                first = at - 1;
            } else if at > 2 && self.at(at - 1) == ":" && self.at(at - 2) == ":" {
                first = at - 2;
            } else {
                return Some(first);
            }
        }
        None
    }

    /// The number of arguments behind a name: in brackets, else to the end of the statement.
    fn given(&self, start: usize) -> Option<u8> {
        let brackets = self.at(start) == "(" && self.joined(start - 1);
        let mut at = start + usize::from(brackets);
        let (mut count, mut hash, mut item) = (0_u8, false, at);
        for _ in 0..LONGEST_CALL {
            let end = if brackets {
                self.at(at) == ")" || at >= self.tokens.len()
            } else {
                self.ends_statement(at) || self.at(at) == "do"
            };
            if end || self.at(at) == "," {
                let first = (item..at).find(|&index| self.at(index) != "\n");
                if let Some(first) = first {
                    let pair = (first..at).any(|index| {
                        self.at(index) == "=" && self.at(index + 1) == ">"
                            || index == first
                                && self.at(index + 1) == ":"
                                && self.joined(index)
                                // `using: :param`, no `Shop::Row`
                                && !(self.at(index + 2) == ":" && self.joined(index + 1))
                    });
                    let splat = self.at(first) == "*" || self.at(first) == ".";
                    if splat && self.at(first + 1) != "*" {
                        return Some(NO_ARITY);
                    }
                    if pair || splat {
                        count += u8::from(!hash);
                        hash = true;
                    } else if self.at(first) != "&" {
                        count = count.saturating_add(1);
                    }
                }
                if end {
                    return Some(count);
                }
                item = at + 1;
            }
            at = match self.at(at) {
                "(" | "[" | "{" => self.behind(at)?,
                "\n" if !brackets => return Some(count),
                _ => at + 1,
            };
        }
        Some(NO_ARITY)
    }

    /// A method gives back its last expression and what it returns before.
    fn results(&self, spans: &Spans, facts: &mut Facts, stated: &Stated) {
        for (index, &(start, end)) in spans.iter().enumerate() {
            let Some(symbol) = facts.symbols.get(index) else {
                break;
            };
            if !symbol.kind().is_callable()
                || symbol.name.ends_with(['?', '='])
                || symbol.name.as_str() == "initialize"
            {
                continue;
            }
            let from = self
                .tokens
                .partition_point(|token| (token.start as usize) < start);
            let to = self
                .tokens
                .partition_point(|token| (token.end as usize) <= end);
            if self.at(from) != "def" || to < from + 3 {
                continue;
            }
            let scope = u32::try_from(index).ok();
            // `yield Row.new` hands a row to the block of the caller.
            let handed = Self::between(&self.ends.yields, from..to)
                .first()
                .and_then(|&at| {
                    let value = at + 1 + usize::from(self.at(at + 1) == "(");
                    if self.at(value) == "self" {
                        Some("self".to_owned())
                    } else {
                        let (path, end) = self.path(value)?;
                        (self.ends_statement(end) || self.at(end) == ",").then(|| type_of(&path))
                    }
                });
            if let Some(handed) = handed {
                facts.bindings.push(Binding {
                    scope,
                    name: "yield".into(),
                    type_name: handed.into(),
                    line: symbol.line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: false,
                });
            }
            let documented = scope.and_then(|scope| stated.results.get(&scope));
            let Some(mut result) = self.result(from, to).or_else(|| documented.cloned()) else {
                continue;
            };
            // `new(1)` in a method of the class itself.
            if result == "new()" || result.strip_prefix(facts::TYPEOF_PREFIX) == Some("new") {
                "self".clone_into(&mut result);
            } else if result.starts_with("new().") && !symbol.owner.is_empty() {
                result = format!("{}.{result}", symbol.owner);
            }
            // The comment speaks where nothing follows from the code.
            if let Some(documented) = documented.filter(|documented| **documented != result) {
                result = format!("{result}{}{documented}", facts::HANDED_MARK);
            }
            facts.bindings.push(Binding {
                scope,
                name: String::new().into(),
                type_name: result.into(),
                line: symbol.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
    }

    /// The start of the body, of the value of its last statement and what is behind that.
    fn ending(&self, from: usize, to: usize) -> Option<(usize, usize, usize)> {
        // `def self.open(path)`
        let mut body = from + 2;
        if self.at(body) == "." {
            body += 2;
        }
        if self.at(body) == "(" {
            body = self.behind(body)?;
        }
        if self.at(body) == "=" {
            return Some((body, body + 1, to));
        }
        let mut last = to.checked_sub(1)?;
        if self.at(last) != "end" {
            return None;
        }
        // What `ensure` and `rescue` of the method do is not its result.
        let column = |at: usize| {
            let start = self.tokens[at].start as usize;
            start - self.text[..start].rfind('\n').map_or(0, |end| end + 1)
        };
        let clauses = Self::between(&self.ends.clauses, body..last);
        if !clauses.is_empty() {
            let own = column(from);
            let clause = clauses
                .iter()
                .take(MOST_RETURNS)
                .find(|&&at| column(at) == own);
            last = clause.copied().unwrap_or(last);
        }
        while last > body && matches!(self.at(last - 1), "\n" | ";") {
            last -= 1;
        }
        // The start of the last statement; a chain goes on behind a line that ends or begins
        // with a dot, a bracket stays open.
        let (mut start, mut depth) = (last, 0_usize);
        // `@row ||= begin .. end`, `if sold .. else .. end`
        let branch = self.branches.inside.get(last - 1).copied().flatten();
        let branch = branch.and_then(|branch| self.branches.ranges.get(branch as usize));
        if let Some(&(first, _)) = branch.filter(|range| range.1 == last - 1 && range.0 >= body) {
            start = first;
        }
        let end = start;
        while start > body {
            if end - start > LONGEST_CALL {
                return None;
            }
            match self.at(start - 1) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => depth = depth.checked_sub(1)?,
                "\n" | ";" if depth == 0 => {
                    let goes_on = matches!(self.at(start), "." | "&")
                        || matches!(self.at(start.saturating_sub(2)), "." | "," | "\\");
                    if !goes_on {
                        break;
                    }
                }
                _ => {}
            }
            start -= 1;
        }
        if start == body
            && self.at(start) != "\n"
            && !matches!(self.at(start.saturating_sub(1)), ";" | ")")
        {
            // `def rows a, b` without brackets.
            return None;
        }
        if self.at(start) == "return" {
            start += 1;
        } else if self.at(start + 1) == "=" && !matches!(self.at(start + 2), "=" | "~" | ">") {
            start += 2;
        } else if self.at(start + 1) == "|"
            && self.at(start + 2) == "|"
            && self.at(start + 3) == "="
        {
            start += 4;
        }
        Some((body, start, last))
    }

    fn result(&self, from: usize, to: usize) -> Option<String> {
        let (body, start, last) = self.ending(from, to)?;
        let result = if self.at(start) == "self" && start + 1 >= last {
            "self".to_owned()
        } else {
            self.value(start)?
        };
        // Every other way out has to say the same.
        let returns = Self::between(&self.ends.returns, body..start);
        if returns.len() > MOST_RETURNS {
            return None;
        }
        for &at in returns {
            if !self.ends_statement(at + 1)
                && self.at(at + 1) != "nil"
                && self.value(at + 1).as_deref() != Some(result.as_str())
            {
                return None;
            }
        }
        Some(result)
    }

    fn assignments(&self, scopes: &Scopes<'_>, facts: &mut Facts, stated: &Stated) {
        // Instance variables of a class: one type, whatever method sets it.
        let mut held: FastMap<(u32, &str), Held> = FastMap::default();
        let readers = self.readers(scopes, facts);
        let (_, handed_over) = self.parameters(scopes);
        let mut found: Vec<Binding> = stated.parameters.clone();
        let documented: FastMap<(Option<u32>, String), String> = found
            .iter()
            .map(|it| ((it.scope, it.name.to_string()), it.type_name.to_string()))
            .collect();
        let comments = stated;
        // The calls may tell which of the classes below the stated one it is.
        for binding in &mut found {
            if let Some(scope) = binding.scope
                && handed_over.contains(&(scope, binding.name.as_str()))
            {
                let (stated, name) = (binding.type_name, binding.name);
                let (from, mark) = (facts::HANDED_PREFIX, facts::HANDED_MARK);
                binding.type_name = format!("{from}{scope}:{name}{mark}{stated}").into();
            }
        }
        // Where a group says what its `subject` is.
        let mut stated: Vec<usize> = Vec::new();
        // Parameters without a type, and the block of those that a block takes.
        let mut untyped: Vec<(usize, Option<usize>)> = Vec::new();
        let mut parameters: FastSet<(Option<u32>, &str)> = FastSet::default();
        let locals = self.locals(scopes);
        let mut read = 0;
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            if word == "def" && self.is_keyword(at) {
                let open = at + if self.at(at + 2) == "." { 4 } else { 2 };
                if self.at(open) == "("
                    && at >= read
                    && let Some(end) = self.behind(open)
                {
                    read = end;
                    for name in (open..end).filter(|&name| self.is_word(name)) {
                        let scope = scopes.at(self.tokens[name].start as usize);
                        parameters.insert((scope, self.at(name)));
                        untyped.push((name, None));
                    }
                }
                continue;
            }
            if matches!(word, "let" | "let!" | "subject" | "subject!")
                && self.is_keyword(at)
                && self.starts_statement(at)
            {
                let named =
                    self.at(at + 1) == "(" && self.at(at + 2) == ":" && self.at(at + 4) == ")";
                let subject = word.starts_with("subject");
                let opens = matches!(self.at(at + if named { 5 } else { 1 }), "{" | "do");
                if subject && opens {
                    stated.push(at);
                }
                if (named || subject)
                    && let Some(held) = self
                        .held(at + if named { 5 } else { 1 })
                        // It hides the one of the group around it.
                        .or_else(|| (subject && opens).then(|| facts::HIDING_BINDING.to_owned()))
                {
                    if named {
                        found.push(self.shared(at, self.at(at + 3), &held));
                    }
                    if subject {
                        found.push(self.shared(at, "subject", &held));
                    }
                }
                continue;
            }
            if word == "|" && at > 0 && matches!(self.at(at - 1), "do" | "{") {
                let Some(block) = self.block_at(at - 1) else {
                    continue;
                };
                let plain = self.is_word(at + 1) && matches!(self.at(at + 2), "|" | ",");
                let given = plain.then(|| self.block_value(at - 1)).flatten();
                let end = (at + 1..self.tokens.len()).find(|&end| self.at(end) == "|");
                let names = at + 1 + usize::from(given.is_some())..end.unwrap_or(at + 1);
                untyped.extend(
                    names
                        .filter(|&name| self.is_word(name))
                        .map(|name| (name, Some(block))),
                );
                if let Some(given) = given {
                    found.push(self.block_parameter(scopes, at + 1, block, given));
                }
                continue;
            }
            // `self.row = Row.new` sets `@row` through its writer.
            let own = word == "self" && self.at(at + 1) == "." && self.starts_statement(at);
            let (at, word) = if own {
                (at + 2, self.at(at + 2))
            } else {
                (at, word)
            };
            if !self.is_word(at) || !own && !self.starts_statement(at) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let value = if self.at(at + 1) == "=" && !matches!(self.at(at + 2), "=" | "~" | ">") {
                at + 2
            } else if self.at(at + 1) == "|" && self.at(at + 2) == "|" && self.at(at + 3) == "=" {
                at + 4
            } else {
                continue;
            };
            if self.at(value) == "nil" {
                continue;
            }
            let written = self.value(value);
            if own || word.starts_with('@') {
                if let Some(class) = self.class_at(scopes, start, facts) {
                    let bare = word.trim_start_matches('@');
                    // `@state = @state.with(rows: 1)` changes no type.
                    let same = written.as_deref().is_some_and(|written| {
                        let path = written
                            .strip_prefix(facts::TYPEOF_PREFIX)
                            .unwrap_or(written);
                        path.strip_prefix('@')
                            .and_then(|path| path.strip_prefix(bare))
                            == Some(".with()")
                    });
                    if same {
                        continue;
                    }
                    let known = held.entry((class, bare)).or_default();
                    // A path that begins with a local of the method means nothing outside of it,
                    // but the calls of the method tell what a parameter is.
                    let handed = written.as_deref().and_then(|written| {
                        let scope = scopes.at(start);
                        handed::from_parameter(written, scope, &handed_over, &documented)
                    });
                    // `@scanner = scanner` of a method means the same in the whole class.
                    let of_class = |written: &String| {
                        let path = written
                            .strip_prefix(facts::TYPEOF_PREFIX)
                            .unwrap_or(written);
                        let head = path.split(['.', '(']).next().unwrap_or_default();
                        let scope = scopes.at(start);
                        path.starts_with(|ch: char| ch.is_ascii_uppercase())
                            || head.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
                                && !path.contains([':', '@'])
                                && self.inside[at].is_none()
                                && !locals.contains(&(scope, head))
                                && !parameters.contains(&(scope, head))
                    };
                    let written = written.filter(of_class);
                    known.unsure |= written.is_none() && handed.is_none();
                    let types = match handed {
                        Some(_) => &mut known.handed,
                        None => &mut known.types,
                    };
                    if let Some(written) = handed.or(written)
                        && !types.contains(&written)
                    {
                        // A class says more than a method that gives something.
                        let class = is_constant(&written);
                        let known_class = types.iter().any(|known| is_constant(known));
                        if class && !known_class && !types.is_empty() {
                            known.unsure = true;
                            types.clear();
                        }
                        if !class && known_class {
                            known.unsure = true;
                        } else if types.len() < 2 {
                            types.push(written);
                        }
                    }
                    continue;
                }
                if let Some(written) = written.filter(|_| !own) {
                    let mut binding = self.binding(scopes, at, written, false, None);
                    let path = binding.type_name.as_str();
                    let path = path.strip_prefix(facts::TYPEOF_PREFIX).unwrap_or(path);
                    let head = path.split(['.', '(']).next().unwrap_or_default();
                    // `@app = app` of a parameter says nothing about another `app` of the file.
                    if parameters.contains(&(binding.scope, head)) {
                        binding.type_name = facts::HIDING_BINDING.into();
                        binding.visibility = self.inside[at].map(|block| self.block_bytes(block));
                    }
                    // Blocks of a test share their object.
                    binding.scope = None;
                    found.push(binding);
                }
            } else if let Some(written) = written
                && !word.starts_with(|ch: char| ch.is_ascii_uppercase())
            {
                found.push(self.binding(scopes, at, written, false, None));
            }
        }
        // Without a `subject` of its own a group has a new object of the described class.
        let mut subjects = (0..self.tokens.len())
            .filter(|&at| matches!(self.at(at), "subject" | "subject!") && self.is_keyword(at));
        if subjects.next().is_some() {
            let groups: FastSet<Option<u32>> = stated.iter().map(|&at| self.inside[at]).collect();
            // The block around another one comes first.
            let mut covered: Vec<bool> = Vec::with_capacity(self.blocks.len());
            for (index, block) in self.blocks.iter().enumerate() {
                let above = groups.contains(&u32::try_from(index).ok())
                    || block.around.map_or(groups.contains(&None), |around| {
                        covered.get(around as usize).copied().unwrap_or(false)
                    });
                covered.push(above);
                if let Some(class) = &block.described
                    && !above
                {
                    let mut binding = self.shared(block.open, "subject", class);
                    binding.line = self.tokens[block.open].line;
                    binding.visibility = Some(self.block_bytes(index as u32));
                    found.push(binding);
                }
            }
        }
        found.extend(self.told(scopes));
        // A parameter without a type hides what else has its name.
        let typed: FastSet<&str> = found
            .iter()
            .chain(&facts.bindings)
            .map(|binding| binding.name.as_str())
            .collect();
        let mut hidden: FastSet<usize> = FastSet::default();
        let mut hides: Vec<Binding> = Vec::new();
        // `row = Row.new` of a parameter tells what it is without an argument.
        let own: FastSet<u32> = found.iter().map(|binding| binding.value_byte).collect();
        for (at, block) in untyped {
            let told = block.is_none() && own.contains(&self.tokens[at].start);
            if typed.contains(self.at(at)) && !told && hidden.insert(at) {
                let hiding = facts::HIDING_BINDING.to_owned();
                hides.push(match block {
                    Some(block) => self.block_parameter(scopes, at, block, hiding),
                    None => self.binding(scopes, at, hiding, false, None),
                });
            }
        }
        // `row = rows[0]`, `rescue => row`: whatever the name was before, it is that no more.
        let mut stated: FastMap<&str, Vec<StatedType>> = FastMap::default();
        for binding in found.iter().chain(&facts.bindings) {
            if binding.value_byte != NO_BYTE && !binding.name.starts_with('@') {
                stated.entry(binding.name.as_str()).or_default().push((
                    binding.value_byte,
                    binding.scope,
                    binding.type_name,
                ));
            }
        }
        for types in stated.values_mut() {
            types.sort_unstable_by_key(|(byte, ..)| *byte);
        }
        let given: FastSet<(u32, Name)> = found
            .iter()
            .chain(&facts.bindings)
            .filter(|binding| binding.visibility.is_some())
            .map(|binding| (binding.value_byte, binding.name))
            .collect();
        self.each_local(|at, block| {
            let Some(types) = stated.get(self.at(at)) else {
                return;
            };
            if hidden.contains(&at) {
                return;
            }
            let start = self.tokens[at].start;
            let scope = scopes.at(start as usize);
            if let Some(block) = block {
                let handed = self.tokens[self.blocks[block].open.saturating_sub(1)].start;
                if !given.contains(&(handed, self.at(at).into())) {
                    let hiding = facts::HIDING_BINDING.to_owned();
                    hides.push(self.block_parameter(scopes, at, block, hiding));
                }
                return;
            }
            let own = types
                .binary_search_by_key(&start, |(byte, ..)| *byte)
                .ok()
                .map(|own| &types[own]);
            let branch = self.branch_end(at);
            if own.is_none() {
                let hiding = facts::HIDING_BINDING.to_owned();
                hides.push(self.binding(scopes, at, hiding, false, None));
            }
            // Behind the branch the name can still be what it was in front of it.
            let Some((first, end)) = branch else { return };
            let first = self.tokens[first].start;
            let before = types[..types.partition_point(|(byte, ..)| *byte < first)]
                .iter()
                .rev()
                .take(MOST_VALUES)
                .find(|(_, home, _)| *home == scope);
            if let (Some((_, _, before)), Some(token)) = (before, self.tokens.get(end)) {
                let kept = own.map_or(before, |(.., own)| own);
                let mut binding = self.binding(scopes, at, kept.to_string(), false, None);
                binding.line = token.line;
                binding.value_byte = token.start;
                hides.push(binding);
            }
        });
        found.append(&mut hides);
        // `table = new([])` in `def self.open` makes one of the class around it.
        for binding in &mut found {
            if binding.type_name.as_str() == "new()"
                && let Some(method) = binding.scope.and_then(|at| facts.symbols.get(at as usize))
                && method.signature.starts_with("def self.")
                && !method.owner.is_empty()
            {
                binding.type_name = method.owner;
            }
        }
        // `shop = Class.new(Shop)` is more than a class.
        let made: FastSet<(&str, u32)> = found
            .iter()
            .map(|binding| (binding.name.as_str(), binding.value_byte))
            .collect();
        facts.bindings.retain(|binding| {
            !matches!(binding.type_name.as_str(), "Class" | "Module")
                || !made.contains(&(binding.name.as_str(), binding.value_byte))
        });
        // The readers of the syntax know the assignments of a new object already.
        let known: FastSet<(&str, u32)> = facts
            .bindings
            .iter()
            .filter(|binding| binding.value_byte != NO_BYTE)
            .map(|binding| (binding.name.as_str(), binding.value_byte))
            .collect();
        let mut values: FastMap<(Option<u32>, &str), usize> = FastMap::default();
        for binding in &found {
            *values
                .entry((binding.scope, binding.name.as_str()))
                .or_default() += 1;
        }
        found.retain(|binding| {
            let name = binding.name.as_str();
            !known.contains(&(name, binding.value_byte))
                && values
                    .get(&(binding.scope, name))
                    .is_none_or(|&count| count <= MOST_VALUES)
        });
        facts.bindings.extend(found);
        let mut held: Vec<_> = held.into_iter().collect();
        for (_, written) in &mut held {
            if written.types.is_empty() {
                written.types = std::mem::take(&mut written.handed);
            } else {
                written.unsure |= !written.handed.is_empty();
            }
        }
        held.sort_unstable();
        let read: FastSet<(u32, &str)> = held
            .iter()
            .filter(|(own, written)| written.types.len() == 1 && readers.contains(own))
            .map(|&(own, _)| own)
            .collect();
        self.read_fields(&read, scopes, facts);
        for reference in &mut facts.refs {
            let receiver = reference.qualifier.as_deref();
            if let Some(kept) = receiver.and_then(checks::without_copies) {
                reference.qualifier = Some(kept.into());
            }
        }
        let mut fields: FastSet<(u32, &str)> = FastSet::default();
        for ((class, name), written) in held {
            let unsure = written.unsure;
            let [written] = written.types.as_slice() else {
                continue;
            };
            facts.bindings.push(Binding {
                scope: Some(class),
                name: format!("@{name}").into(),
                type_name: written.as_str().into(),
                line: facts.symbols[class as usize].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: false,
            });
            let known = is_constant(written) || written.starts_with(facts::HANDED_PREFIX);
            fields.insert((class, name));
            if known && !unsure && readers.contains(&(class, name)) {
                add_field(facts, class, name, written.clone());
            }
        }
        // `# @return [Row]` in front of `attr_reader :row`, where the code does not tell.
        for (class, name, written) in &comments.fields {
            if !fields.contains(&(*class, name.as_str())) {
                add_field(facts, *class, name, written.clone());
            }
        }
    }

    /// Whether the word is no name: `row.end`, `:end`, `end:` and `def end` are.
    fn is_keyword(&self, at: usize) -> bool {
        let before = at.checked_sub(1).map_or("", |before| self.at(before));
        let named = matches!(before, "." | "def" | "alias" | "undef")
            || before == ":" && self.joined(at - 1);
        let key = self.at(at + 1) == ":" && self.joined(at) && self.at(at + 2) != ":";
        self.is_word(at) && !named && !key
    }

    /// `x = if a`, not `x if a`.
    fn starts_value(&self, at: usize) -> bool {
        self.starts_statement(at)
            || matches!(
                self.at(at - 1),
                "=" | ","
                    | "["
                    | "&"
                    | "|"
                    | "!"
                    | ">"
                    | "?"
                    | ":"
                    | "+"
                    | "and"
                    | "or"
                    | "not"
                    | "when"
                    | "in"
                    | "if"
                    | "unless"
                    | "elsif"
                    | "while"
                    | "until"
            )
            || self.at(at - 1).ends_with("#{")
    }

    /// `def rows = []` has no `end`; `def rows=(rows)` has one.
    fn is_endless(&self, def: usize) -> bool {
        let mut at = def + 2;
        if self.at(at) == "." {
            at += 2;
        }
        if self.at(at) == "(" {
            let Some(behind) = self.behind(at) else {
                return false;
            };
            at = behind;
        }
        self.at(at) == "=" && (self.at(at - 1) == ")" || !self.joined(at - 1))
    }

    /// `rows.map { .. }` and `-> { .. }`, not `x = { .. }`.
    fn opens_block(&self, brace: usize) -> bool {
        let Some(before) = brace.checked_sub(1) else {
            return false;
        };
        match self.at(before) {
            ")" => true,
            ">" => before > 0 && self.at(before - 1) == "-",
            "return" | "and" | "or" | "not" | "if" | "unless" | "while" | "until" | "when"
            | "in" | "then" | "do" | "else" | "elsif" | "case" | "yield" => false,
            _ => self.is_word(before),
        }
    }

    /// All blocks, the innermost one around each token and the branches, in one pass.
    fn open_blocks(&self) -> (Vec<Block>, Vec<Option<u32>>, Branches) {
        let mut branches = Branches::default();
        // The branch that each entry of `open` starts.
        let mut started: Vec<(Option<u32>, bool)> = Vec::new();
        let mut blocks: Vec<Block> = Vec::new();
        let mut inside = Vec::with_capacity(self.tokens.len());
        let mut open: Vec<Open> = Vec::new();
        let mut current: Option<u32> = None;
        // `class << self` with the number of things that were open.
        let mut of_class: Option<(usize, usize)> = None;
        for at in 0..self.tokens.len() {
            inside.push(current);
            branches
                .inside
                .push(started.last().and_then(|&(branch, _)| branch));
            let word = self.at(at);
            let in_loop = matches!(open.last(), Some(Open::Loop));
            let (block, repeats) = match word {
                "\n" | ";" => {
                    if in_loop {
                        open.pop();
                        open.push(Open::Word(None));
                    }
                    continue;
                }
                "{" => (self.opens_block(at), false),
                "}" => {
                    let Some(&Open::Brace(closed)) = open.last() else {
                        continue;
                    };
                    open.pop();
                    started.pop();
                    if let Some(index) = closed {
                        blocks[index as usize].close = at;
                        current = blocks[index as usize].around;
                    }
                    continue;
                }
                _ if !self.is_keyword(at) => continue,
                "end" => {
                    let closed = match open.last() {
                        Some(&Open::Word(closed)) => closed,
                        Some(Open::Loop) => None,
                        _ => continue,
                    };
                    open.pop();
                    if let Some((outside, start)) = of_class
                        && outside == open.len()
                    {
                        let end = self.tokens[at].start as usize;
                        branches.of_class.push(start..end);
                        of_class = None;
                    }
                    if let Some((Some(branch), true)) = started.pop() {
                        branches.ranges[branch as usize].1 = at;
                    }
                    if let Some(index) = closed {
                        blocks[index as usize].close = at;
                        current = blocks[index as usize].around;
                    }
                    continue;
                }
                "do" if in_loop => {
                    open.pop();
                    open.push(Open::Word(None));
                    continue;
                }
                "do" => (true, false),
                "def" if !self.is_endless(at) => (false, false),
                "class" | "module" | "begin" | "case" => (false, false),
                "if" | "unless" if self.starts_value(at) => (false, false),
                "for" => (false, true),
                "while" | "until" if self.starts_value(at) => (false, true),
                _ => continue,
            };
            if word == "class"
                && (self.at(at + 1), self.at(at + 2), self.at(at + 3)) == ("<", "<", "self")
            {
                of_class = Some((open.len(), self.tokens[at].start as usize));
            }
            let opened = block.then_some(blocks.len() as u32);
            if block {
                blocks.push(Block {
                    open: at,
                    close: self.tokens.len() - 1,
                    around: current,
                    object: Object::Same,
                    foreign: None,
                    class: None,
                    group: None,
                    described: None,
                });
                current = opened;
            }
            let own = matches!(
                word,
                "if" | "unless" | "case" | "begin" | "while" | "until" | "for"
            );
            let around = started.last().and_then(|&(branch, _)| branch);
            started.push(if own {
                branches.ranges.push((at, at));
                (u32::try_from(branches.ranges.len() - 1).ok(), true)
            } else {
                (around, false)
            });
            open.push(match (word, repeats) {
                ("{", _) => Open::Brace(opened),
                (_, true) => Open::Loop,
                _ => Open::Word(opened),
            });
        }
        let mut next = OPEN;
        branches.modifiers = vec![OPEN; self.tokens.len()];
        for at in (0..self.tokens.len()).rev() {
            branches.modifiers[at] = next;
            if matches!(self.at(at), "if" | "unless" | "while" | "until")
                && self.is_keyword(at)
                && !self.starts_value(at)
            {
                next = at as u32;
            }
        }
        (blocks, inside, branches)
    }

    /// Where the branch ends that decides whether the statement at `at` runs: its `end`, or the
    /// line of `row = load unless row`.
    fn branch_end(&self, at: usize) -> Option<(usize, usize)> {
        let line = self.line_end(at);
        let modified = self
            .branches
            .modifiers
            .get(at)
            .is_some_and(|&word| (word as usize) < line);
        if modified {
            return Some((at, line));
        }
        let branch = (*self.branches.inside.get(at)?)?;
        self.branches.ranges.get(branch as usize).copied()
    }

    /// Where the call in front of a block starts, and its name: `store` and `open` of
    /// `store.open(1) do`.
    fn callee(&self, open: usize) -> Option<(usize, usize)> {
        if self.at(open) == "{" {
            let start = self.receiver_start(open)?;
            let last = open - 1;
            let name = if self.at(last) == ")" {
                self.before(last)?.checked_sub(1)?
            } else {
                last
            };
            return self.is_word(name).then_some((start, name));
        }
        // Back over the arguments; a line goes on behind a comma and in front of a dot.
        let mut start = open;
        while start > 0 && self.at(start - 1) != "=" {
            let goes_on = self.at(start - 1) == "\n"
                && (self.at(start) == "." || start > 1 && self.at(start - 2) == ",");
            if self.starts_statement(start) && !goes_on {
                break;
            }
            start -= 1;
            if matches!(self.at(start), ")" | "]" | "}") {
                start = self.before(start)?;
            }
        }
        start += usize::from(self.at(start) == "return");
        let mut name = start;
        loop {
            if name >= open || !self.is_word(name) {
                return None;
            }
            let mut next = name + 1;
            while matches!(self.at(next), "(" | "[") && self.joined(next - 1) {
                next = self.behind(next)?;
            }
            if self.at(next) == "{" {
                next = self.behind(next)?;
            }
            while self.at(next) == "\n" {
                next += 1;
            }
            if self.at(next) == "&" && self.at(next + 1) == "." {
                next += 1;
            }
            if next < open && self.at(next) == "." && self.at(next + 1) != "." {
                name = next + 1;
            } else if next < open
                && self.at(next) == ":"
                && self.at(next + 1) == ":"
                && self.joined(name)
            {
                name = next + 2;
            } else {
                return Some((start, name));
            }
        }
    }

    fn object(&self, index: usize) -> Object {
        let block = &self.blocks[index];
        let Some((start, name)) = self.callee(block.open) else {
            return Object::Same;
        };
        let (word, dotted) = (self.at(name), name > start);
        // The body of `Pair = Struct.new(:left) do` is one of a class.
        if self.names_class(start) {
            return Object::Same;
        }
        let hands = self.at(block.open + 1) == "|";
        if word == "new" && dotted {
            let (from, to) = (self.tokens[start].start, self.tokens[name - 1].start);
            let class = &self.text[from as usize..to as usize];
            return match class {
                "Class" => {
                    let first = name + 1 + usize::from(self.at(name + 1) == "(");
                    let above = (first < block.open).then(|| self.path(first)).flatten();
                    let above = above.map(|(path, _)| path).filter(|path| is_constant(path));
                    Object::Class(above.unwrap_or_else(|| self.mixed_in(index)))
                }
                "Module" => Object::Class(self.mixed_in(index)),
                "Struct" | "Proc" | "Thread" => Object::Same,
                _ if hands => Object::Same,
                _ if is_constant(class) => Object::Made(class.to_owned()),
                _ => Object::Unknown(String::new()),
            };
        }
        let foreign = block
            .around
            .is_some_and(|around| self.blocks[around as usize].foreign.is_some());
        // `rows.each do |row|` hands its values over and stays where it is.
        if SAME_OBJECT.contains(&word)
            || word == "define" && self.at(start) == "Data"
            || dotted && hands
            || !foreign && TEST_GROUPS.contains(&word)
        {
            Object::Same
        } else {
            Object::Unknown(self.path_text(start, name + 1).unwrap_or_default())
        }
    }

    /// The object of the block, inside of the class that starts at `class`: the byte behind the
    /// start of a class that a block makes, and the objects around as `RUBY_BLOCK_PREFIX` has them.
    fn object_around(&self, block: u32, class: usize) -> Option<(u32, String)> {
        let start = |index: u32| self.tokens[self.blocks[index as usize].open].start;
        let inside = |index: &u32| start(*index) as usize >= class;
        let mut around = self.blocks[block as usize].foreign.filter(inside);
        let mut objects = String::new();
        for level in 0..MOST_LEVELS {
            let Some(index) = around else {
                if level == 0 {
                    return None;
                }
                break;
            };
            if level > 0 {
                objects.push('<');
            }
            let block = &self.blocks[index as usize];
            match &block.object {
                Object::Same => {}
                Object::Unknown(callee) => {
                    objects.push('&');
                    objects.push_str(callee);
                }
                Object::Made(class) => objects.push_str(class),
                Object::Class(class) => {
                    objects.push_str(class);
                    break;
                }
            }
            around = block
                .around
                .and_then(|around| self.blocks[around as usize].foreign)
                .filter(inside);
        }
        let made = self.blocks[block as usize].class.filter(inside);
        Some((made.map_or(0, |index| start(index) + 1), objects))
    }

    fn block_bytes(&self, block: u32) -> std::ops::Range<u32> {
        let block = &self.blocks[block as usize];
        self.tokens[block.open].start..self.tokens[block.close].end
    }

    /// A name alone in a block is called on the object of the block. A method without a class
    /// belongs to its block.
    fn block_calls(&self, spans: &Spans, facts: &mut Facts) {
        // `let(:app) { .. }` is the test's own `app`.
        let mut held: FastMap<&str, FastSet<Option<u32>>> = FastMap::default();
        for at in 0..self.tokens.len() {
            if matches!(self.at(at), "let" | "let!" | "subject" | "subject!")
                && self.at(at + 1) == "("
                && self.at(at + 2) == ":"
            {
                held.entry(self.at(at + 3))
                    .or_default()
                    .insert(self.inside[at]);
            }
        }
        for (index, block) in self.blocks.iter().enumerate() {
            if block.described.is_some() {
                held.entry("subject")
                    .or_default()
                    .insert(u32::try_from(index).ok());
            }
        }
        // It holds in its group, but not in a class that the group makes.
        let is_held = |reference: &facts::Ref| {
            let Some(groups) = held.get(reference.name.as_str()) else {
                return false;
            };
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            let mut around = self.inside.get(at).copied().flatten();
            while let Some(block) = around {
                if groups.contains(&Some(block)) {
                    return true;
                }
                let block = &self.blocks[block as usize];
                if matches!(block.object, Object::Class(_)) {
                    return false;
                }
                around = block.around;
            }
            groups.contains(&None)
        };
        let calls = |reference: &facts::Ref| {
            reference.qualifier.is_none()
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && !reference
                    .name
                    .starts_with(|ch: char| ch.is_ascii_uppercase())
        };
        facts.refs.retain(|reference| {
            !calls(reference) || !matches!(reference.arity, 0 | NO_ARITY) || !is_held(reference)
        });
        // The byte where the class around each symbol starts; what is around comes first.
        let mut classes: Vec<usize> = Vec::with_capacity(facts.symbols.len());
        for (index, symbol) in facts.symbols.iter().enumerate() {
            let around = symbol
                .parent
                .and_then(|parent| classes.get(parent as usize))
                .copied()
                .unwrap_or(0);
            let own = spans.get(index).filter(|_| symbol.kind().is_type());
            classes.push(own.map_or(around, |span| span.0));
        }
        for reference in &mut facts.refs {
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            if !calls(reference) || self.at(at) != reference.name.as_str() {
                continue;
            }
            // `rows` where a value stands has no arguments; `:rows` hands the method on.
            if reference.kind == RefKind::Value && (at == 0 || self.at(at - 1) != ":") {
                reference.arity = 0;
            }
            let Some(block) = self.inside[at] else {
                continue;
            };
            let class = reference
                .scope
                .and_then(|scope| classes.get(scope as usize))
                .copied()
                .unwrap_or(0);
            if let Some((made, object)) = self.object_around(block, class) {
                let qualifier = format!("{}{made}:{object}", facts::RUBY_BLOCK_PREFIX);
                reference.qualifier = Some(qualifier.into());
            }
        }
        for (index, &(start, _)) in spans.iter().enumerate() {
            let Some(symbol) = facts.symbols.get(index) else {
                break;
            };
            if symbol.parent.is_some() || !symbol.kind().is_callable() {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| (token.start as usize) < start);
            let Some(block) = self.inside.get(at).copied().flatten() else {
                continue;
            };
            // `helpers do def user .. end`: the blocks beside it call `user`. The methods of a new
            // class are its own.
            let own = &self.blocks[block as usize];
            let beside = match (&own.object, own.around) {
                (Object::Class(_), _) | (_, None) => String::new(),
                (_, Some(around)) => {
                    let bytes = self.block_bytes(around);
                    format!("{}:{}", bytes.start, bytes.end)
                }
            };
            facts.bindings.push(Binding {
                scope: u32::try_from(index).ok(),
                name: "def".into(),
                type_name: beside.into(),
                line: symbol.line,
                visibility: Some(self.block_bytes(block)),
                value_byte: NO_BYTE,
                declared: false,
            });
        }
    }

    /// The names of `attr_reader :rows` and `def_delegators :@rows, :size`:
    /// a method of such a name elsewhere is not the only one.
    fn other_names(&self, facts: &mut Facts) {
        let mut read = 0;
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            let lists = matches!(
                word,
                "attr"
                    | "attr_reader"
                    | "attr_accessor"
                    | "def_delegator"
                    | "def_delegators"
                    | "def_instance_delegator"
                    | "def_instance_delegators"
                    | "delegate"
            );
            if !lists || at < read || !self.is_keyword(at) || !self.starts_statement(at) {
                continue;
            }
            let mut end = self.line_end(at);
            while self.at(end - 1) == "," && end < self.tokens.len() {
                end = self.line_end(end + 1);
            }
            read = end;
            for name in at + 1..end {
                let symbol = self.at(name - 1) == ":" && self.joined(name - 1);
                if self.is_word(name) && symbol {
                    facts.bindings.push(Binding {
                        scope: None,
                        name: format!("{}{}", facts::RUBY_OTHER_NAME, self.at(name)).into(),
                        type_name: String::new().into(),
                        line: self.tokens[name].line,
                        visibility: None,
                        value_byte: NO_BYTE,
                        declared: false,
                    });
                }
            }
        }
    }

    /// The names that a method or the file binds: parameters, assigned names, `rescue => e`.
    fn locals(&self, scopes: &Scopes<'_>) -> FastSet<(Option<u32>, &str)> {
        let mut locals = FastSet::default();
        self.each_local(|at, _| {
            locals.insert((scopes.at(self.tokens[at].start as usize), self.at(at)));
        });
        locals
    }

    /// Calls `found` with every name that is bound and the block that has it for itself.
    fn each_local(&self, mut found: impl FnMut(usize, Option<usize>)) {
        let mut bind = |at: usize, block: Option<usize>| {
            if self.is_word(at) {
                found(at, block);
            }
        };
        // Up to here every word is bound, and every `rescue` read.
        let (mut read, mut rescued) = (0, 0);
        for at in 0..self.tokens.len() {
            let before = at.checked_sub(1).map_or("", |before| self.at(before));
            let mut block = None;
            let bound = match self.at(at) {
                "def" | ">" | "|" | "for" | "in" if at < read => continue,
                "def" if self.is_keyword(at) => {
                    let open = at + if self.at(at + 2) == "." { 4 } else { 2 };
                    match self.at(open) {
                        "(" => open..self.behind(open).unwrap_or(open),
                        "=" if self.is_endless(at) => open..open,
                        _ => open..self.line_end(open),
                    }
                }
                "|" if matches!(before, "do" | "{") => {
                    let end = (at + 1..self.tokens.len()).find(|&end| self.at(end) == "|");
                    block = self.block_at(at - 1);
                    at + 1..end.unwrap_or(at + 1)
                }
                ">" if before == "-" && self.at(at + 1) == "(" => {
                    let end = self.behind(at + 1).unwrap_or(at + 1);
                    block = self.block_at(end);
                    at + 1..end
                }
                ">" if before == "-" => {
                    let end = (at + 1..self.tokens.len())
                        .find(|&end| matches!(self.at(end), "{" | "do" | "\n"));
                    block = end.and_then(|end| self.block_at(end));
                    at + 1..end.unwrap_or(self.tokens.len())
                }
                "rescue" if self.is_keyword(at) && at >= rescued => {
                    let end = self.line_end(at);
                    rescued = end;
                    let name = (at + 1..end)
                        .find(|&sign| self.at(sign) == ">" && self.at(sign - 1) == "=")
                        .map_or(end, |sign| sign + 1);
                    name..end.min(name + 1)
                }
                "for" if self.is_keyword(at) => at + 1..self.line_end(at),
                // `case row in { name: }`
                "in" if self.starts_statement(at) => at + 1..self.line_end(at),
                "=" if !matches!(self.at(at + 1), "=" | "~" | ">")
                    && !matches!(before, "" | "=" | "!" | "<" | ">") =>
                {
                    // `a, *b = rows`, `a ||= 1`
                    let mut name = at - 1;
                    while name > 0
                        && matches!(self.at(name), "+" | "-" | "*" | "/" | "%" | "|" | "&")
                    {
                        name -= 1;
                    }
                    while self.is_word(name) && (name == 0 || self.at(name - 1) != ".") {
                        bind(name, None);
                        let sign = name.saturating_sub(1);
                        let comma = sign - usize::from(self.at(sign) == "*" && sign > 0);
                        if self.at(comma) != "," || comma == 0 {
                            break;
                        }
                        name = comma - 1;
                    }
                    continue;
                }
                _ => continue,
            };
            if self.at(at) != "rescue" {
                read = read.max(bound.end);
            }
            bound.for_each(|at| bind(at, block));
        }
    }

    /// `@rows ||= build_rows`, `{ rows: build_rows }`: a name alone calls the method of that name
    /// that the file declares, unless a local has it.
    fn bare_names(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let methods: FastSet<&str> = facts
            .symbols
            .iter()
            .filter(|symbol| symbol.kind().is_callable())
            .map(|symbol| symbol.name.as_str())
            .filter(|name| !KEYWORDS.contains(name))
            .collect();
        let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        let locals = self.locals(scopes);
        let mut found = Vec::new();
        for at in 0..self.tokens.len() {
            let name = self.at(at);
            let before = at.checked_sub(1).map_or("", |before| self.at(before));
            // `"#{folder}/rows"`: the method can stand in another part of the class.
            let in_text = before.ends_with("#{")
                && self.at(at + 1).starts_with('}')
                && name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
                && !KEYWORDS.contains(&name);
            if !self.is_word(at) || !in_text && !methods.contains(name) {
                continue;
            }
            let named = matches!(before, "." | "def" | "alias" | "undef")
                || before == ":" && self.joined(at - 1)
                || at > 1 && self.at(at - 2) == "alias";
            // `row(name:)` reads `name`, `row(name: 1)` does not.
            let key = self.at(at + 1) == ":"
                && self.joined(at)
                && !matches!(self.at(at + 2), "," | ")" | "}");
            let called = self.at(at + 1) == "(" && self.joined(at) || self.takes_arguments(at + 1);
            let token = self.tokens[at];
            let scope = scopes.at(token.start as usize);
            if named
                || key
                || called
                || known.contains(&token.start)
                || locals.contains(&(scope, name))
            {
                continue;
            }
            found.push(value(name, None, scope, token.line, token.start));
        }
        facts.refs.extend(found);
    }

    /// The parameter `name` of a block holds in that block alone. Its value is made in front of
    /// the block: `row.each { |row| .. }`.
    fn block_parameter(
        &self,
        scopes: &Scopes<'_>,
        name: usize,
        block: usize,
        type_name: String,
    ) -> Binding {
        let bytes = self.block_bytes(block as u32);
        let mut binding = self.binding(scopes, name, type_name, false, Some(bytes));
        binding.value_byte = self.tokens[self.blocks[block].open.saturating_sub(1)].start;
        binding
    }

    /// What the method in front of the block at `open` hands to it.
    fn block_value(&self, open: usize) -> Option<String> {
        let path = if self.at(open) == "do" {
            let mut start = open;
            while start > 0 && !self.starts_statement(start) {
                start -= 1;
                if matches!(self.at(start), ")" | "]" | "}") {
                    start = self.before(start)?;
                }
            }
            if self.at(start + 1) == "=" {
                start += 2;
            }
            let (path, end) = self.path(start)?;
            if end != open {
                return None;
            }
            path
        } else {
            let first = self.receiver_start(open)?;
            // The path reads over the block, so it ends in front of it.
            let mut path = String::new();
            let mut at = first;
            while at < open {
                match self.at(at) {
                    "(" => {
                        at = self.behind(at)?;
                        path.push_str("()");
                        continue;
                    }
                    "[" => return None,
                    text => path.push_str(text),
                }
                at += 1;
            }
            path
        };
        let path = path.strip_suffix("()").unwrap_or(&path);
        if let Some(class) = path.strip_suffix(".new").filter(|class| is_constant(class)) {
            return Some(class.to_owned());
        }
        if let Some(value) = path.strip_suffix(".tap").or(path.strip_suffix(".then")) {
            return Some(match value.strip_suffix(".new") {
                Some(class) if is_constant(class) => class.to_owned(),
                _ => type_of(value),
            });
        }
        Some(format!("{}{path}()", facts::YIELD_PREFIX))
    }

    /// The class and the name of each `attr_reader :row`.
    fn readers(&self, scopes: &Scopes<'_>, facts: &Facts) -> FastSet<(u32, &'t str)> {
        let mut readers = FastSet::default();
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "attr_reader" | "attr_accessor") || !self.starts_statement(at)
            {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let Some(class) = self.class_at(scopes, start, facts) else {
                continue;
            };
            let mut name = at + 1 + usize::from(self.at(at + 1) == "(");
            while self.at(name) == ":" && self.is_word(name + 1) {
                readers.insert((class, self.at(name + 1)));
                name += 2;
                while matches!(self.at(name), "," | "\n") {
                    name += 1;
                }
            }
        }
        readers
    }

    fn class_at(&self, scopes: &Scopes<'_>, byte: usize, facts: &Facts) -> Option<u32> {
        let mut scope = scopes.at(byte)?;
        while !facts.symbols[scope as usize].kind().is_type() {
            scope = facts.symbols[scope as usize].parent?;
        }
        Some(scope)
    }
}

/// The place behind the bracket that ends `"a", rows[1]].size`.
fn closing_bracket(text: &str) -> Option<usize> {
    let mut depth = 1_usize;
    for (at, ch) in text.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(at + 1);
        }
    }
    None
}

fn add_field(facts: &mut Facts, owner: u32, name: &str, written: String) {
    let at = match facts.fields.iter().position(|group| group.owner == owner) {
        Some(at) => at,
        None => {
            facts.fields.push(Fields {
                owner,
                names: Vec::new(),
                types: Vec::new(),
            });
            facts.fields.len() - 1
        }
    };
    facts.fields[at]
        .names
        .push(FieldName::Text(name.to_owned()));
    facts.fields[at].types.push(written);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect()
    }

    #[test]
    fn assignments_tell_what_a_name_holds() {
        for (code, expected) in [
            ("a = Shop::Row.new(1)\n", &["a Shop::Row"][..]),
            ("a = Row.new b, 1\n", &["a Row"]),
            ("a = Row.new { |x| x }\n", &["a Row", "x Row"]),
            ("a = Row.new do |x|\n", &["a Row", "x Row"]),
            ("a = Row.new(1).load(\"/\")\n", &["a Row.new().load()"]),
            ("a = b.load\n", &["a typeof:b.load"]),
            ("a = Row.new\n  .load(1)\n", &["a Row.new().load()"]),
            ("@a ||= Row.new\n", &["@a Row"]),
            ("a = b + 1\n", &[]),
            ("a = b || Row.new\n", &[]),
            ("a = b ? 1 : 2\n", &[]),
            ("a == Row.new\n", &[]),
            ("a = nil\n", &[]),
            ("open 1 do |a|\n", &["a yield:open()"]),
            ("x.open(1) { |a, b| 1 }\n", &["a yield:x.open()"]),
            ("Row.new(1) { |a| 1 }\n", &["a Row"]),
            (
                "describe Shop::Row do\n  let(:a) { described_class.new(1) }\nend\n",
                &["a Shop::Row"],
            ),
        ] {
            assert_eq!(read(code), expected, "{code}");
        }
    }

    /// No pass looks for the end of something once per token.
    #[test]
    fn repeated_text_is_read_once() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        // Four times the text takes about four times as long; a second pass per token takes 16 times.
        let took = |code: &str| {
            let started = std::time::Instant::now();
            read(code);
            started.elapsed()
        };
        for text in [
            "do |x| ",
            "foo do |x| x.go ",
            "foo { |x| x.go ",
            "x.each { |x| x.go }; ",
            "(",
            "[",
            "{ |",
            ") do |x| ",
            ") { |x| ",
            "->(x",
            "-> x ",
            "a ",
            "|a = b c ",
            "then a = b c ",
            "for x ",
            "rescue a ",
            "Class.new do extend A; ",
            "class A; private :a; ",
            "private ",
            "%i[a b].each do |x| define_method(x) ",
            "define_method(x) ",
            "then attr :a ",
            "then alias a b ",
            "then before_a :b ",
            "A.",
            "a.b(1).",
            "def a(b ",
            "def a; return b; ",
            "describe A do described_class.go; ",
            "let(:a) { A.new }; ",
            "\"#{a ",
            "a = b ? ",
            "a = begin ",
            "a = if b then ",
            "a = [A.new, ",
            "a << A.new; ",
            "a = b.map { ",
            "a.first.",
            "a.select { |b| b }.",
            "if a.is_a?(A) && ",
            "return unless a.is_a?(A); ",
            "case a when A then ",
            "case a; in A => b; ",
            "a, b = A.new, ",
            "def a(b = A.new, ",
            "def a(b, c:) b.d; super; end; ",
            "a(b, c: A.new).d(",
            "a = b.c; d(a); ",
            "A = Struct.new(:b, ",
            "A = Data.define(:b) do def c; end; ",
            "a = Class.new do def b; end; end; ",
            "@a = @a.with(b: ",
            "a.new self.class.new(b), ",
        ] {
            let (short, long) = (text.repeat(2_000), text.repeat(8_000));
            let slack = std::time::Duration::from_millis(50);
            // Another program may slow down one of the readings.
            let steady = (0..5).any(|_| took(&long) < took(&short) * 9 + slack);
            assert!(steady, "{text:?} takes longer the more of it there is");
        }
        proof.keep();
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A\n  attr_reader :b\n  def c(d) = E.new(d)\n  def f(*g, &h)\n    @b ||= E::F.new g, h do |i|\n      return self if i&.j\n    end\n    x = %w[a b].k(\"#{l}\")\n    n = [E.new]\n    n.first.p if n.is_a?(E)\n    r(self, s: n.first) { @t = d.u }\n    V = Struct.new(:w, :y) do\n      def z; w.p; super; end\n    end\n    o = q ? E.new : nil\n    m\n      .n { o }\n  end\nend\n";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
