//! Ruby values: what a method gives back by its last expression, and what a local, an instance
//! variable, an `attr_reader` and an RSpec `let` hold: `res = MockRequest.new(app).get("/")`.

use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};

struct Words<'t> {
    words: TokenText<'t>,
    /// In the order of their start.
    blocks: Vec<Block>,
    /// The innermost block around each token.
    inside: Vec<Option<u32>>,
    ends: Ends,
    /// The statements in the body of a block that mix a module in.
    mixins: FastMap<u32, Vec<usize>>,
}

/// The methods of a class by its place and their name.
type Methods<'t> = FastMap<(Option<u32>, &'t str), Vec<usize>>;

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
    /// `get "/" do`: the called method decides.
    Unknown,
    /// `Shop.new do`
    Made(String),
    /// `Class.new(Shop) do`, empty without a class above.
    Class(String),
}

/// What an `end` or a `}` closes: a block, or none for a hash and for `if .. end`.
enum Open {
    Brace(Option<u32>),
    Word(Option<u32>),
    /// `while x`, whose `do` opens nothing.
    Loop,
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
    let tokens: Vec<Token> = Lexer::new_rb(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let mut words = Words {
        words: TokenText {
            text: source,
            tokens,
        },
        blocks: Vec::new(),
        inside: Vec::new(),
        ends: Ends::default(),
        mixins: FastMap::default(),
    };
    words.ends = words.find_ends();
    (words.blocks, words.inside) = words.open_blocks();
    words.mixins = words.block_mixins();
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
    let scopes = Scopes::new(spans);
    words.hidden(&scopes, facts);
    words.calls(facts);
    words.defined_methods(&scopes, facts);
    words.supers(&scopes, facts);
    words.symbols(&scopes, facts);
    words.mixins(&scopes, facts);
    words.receivers(&scopes, facts);
    words.bare_names(&scopes, facts);
    words.block_calls(spans, facts);
    words.other_names(facts);
    words.results(spans, facts);
    words.assignments(&scopes, facts);
}

fn is_constant(path: &str) -> bool {
    path.split("::")
        .all(|name| name.starts_with(|ch: char| ch.is_ascii_uppercase()))
}

/// `Row` of `Row.new()`; the call or the value for anything else.
fn type_of(path: &str) -> String {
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

impl Words<'_> {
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
                | "end" => return None,
                "described_class" if path.is_empty() => path.push_str(self.described(index)?),
                _ => path.push_str(name),
            }
            index += 1;
            if self.at(index) == "(" && self.joined(index - 1) {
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
        let (held, end) = match self.new_class(start) {
            Some(made) => made,
            None => self.path(start).map(|(path, end)| (type_of(&path), end))?,
        };
        (self.ends_statement(end) || self.at(end) == "do").then_some(held)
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
        let class = above.map_or(mixed, |(path, _)| path);
        (!class.is_empty()).then_some((class, end))
    }

    /// What the class or the module of a block mixes in: `Dsl&Rows`.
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
        paths.join("&")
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
            if !matches!(self.at(at), "include" | "extend" | "prepend")
                || !self.starts_statement(at)
            {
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
    fn defined_methods(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let (mut lists, mut made) = (0, 0);
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "define_method" | "define_singleton_method")
                || at > 0 && self.at(at - 1) == "."
            {
                continue;
            }
            let name = at + 1 + usize::from(self.at(at + 1) == "(");
            let Some((before, variable, behind)) = self.made_name(name) else {
                continue;
            };
            let start = self.tokens[at].start as usize;
            let in_method = scopes
                .at(start)
                .is_some_and(|scope| facts.symbols[scope as usize].kind().is_callable());
            lists += usize::from(variable.is_some());
            if variable.is_some() && (lists > MOST_LISTS || made >= MOST_MADE) {
                continue;
            }
            let mut names = match variable {
                None => vec![before.to_owned()],
                Some(variable) => self
                    .values_of(variable, at, in_method)
                    .into_iter()
                    .map(|value| format!("{before}{value}{behind}"))
                    .collect(),
            };
            names.sort_unstable();
            names.dedup();
            names.truncate(MOST_MADE);
            made += names.len();
            let parent = self.class_at(scopes, start, facts);
            let mut symbol = line_symbol(
                self.text,
                SymKind::Method,
                "",
                start,
                self.tokens[at].line,
                '#',
            );
            symbol.exported = true;
            symbol.parent = parent;
            if let Some(parent) = parent {
                symbol.owner = facts.symbols[parent as usize].name;
            }
            facts.symbols.extend(names.into_iter().map(|name| Symbol {
                name: name.into(),
                ..symbol.clone()
            }));
        }
    }

    /// The name of a new method: its text, or the text around a variable: `:open`, `name`,
    /// `"#{name}="`.
    fn made_name(&self, at: usize) -> Option<(&str, Option<usize>, &str)> {
        if let Some(name) = self.literal(at) {
            return Some((name, None, ""));
        }
        if self.is_word(at) {
            // `name.downcase` is another name.
            let same = self.at(at + 1) != "." || matches!(self.at(at + 2), "to_sym" | "to_s");
            return same.then_some(("", Some(at), ""));
        }
        let text = self.at(at);
        let before = text
            .strip_prefix(':')
            .unwrap_or(text)
            .strip_prefix('"')?
            .strip_suffix("#{")?;
        let behind = self.at(at + 2).strip_prefix('}')?.strip_suffix('"')?;
        (self.is_word(at + 1) && !before.contains("#{")).then_some((before, Some(at + 1), behind))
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

    /// What the variable of the block or the method around `at` runs over, as far as the file
    /// spells it out.
    fn values_of(&self, variable: usize, at: usize, in_method: bool) -> Vec<&str> {
        let given = |name: &str| match in_method {
            true => self.given_names(name, at),
            false => Vec::new(),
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
                return Vec::new();
            };
            if !matches!(self.at(list + 2), "each" | "each_key") || self.at(list + 1) != "." {
                return Vec::new();
            }
            return match self.at(list) {
                "]" | "}" => self
                    .before(list)
                    .map_or_else(Vec::new, |list| self.listed(list)),
                name if self.is_word(list)
                    && name.starts_with(|ch: char| ch.is_ascii_uppercase()) =>
                {
                    // `NAMES = %i[get put].freeze`
                    let value = (0..self.tokens.len()).find(|&at| {
                        self.at(at) == name
                            && self.starts_statement(at)
                            && self.at(at + 1) == "="
                            && self.at(at + 2) != "="
                    });
                    value.map_or_else(Vec::new, |value| self.listed(value + 2))
                }
                name if self.is_word(list) => given(name),
                _ => self.listed(list),
            };
        }
        given(name)
    }

    /// `%i[get put]`, `[:get, "put"]`, `{ get: 1, put: 2 }`
    fn listed(&self, start: usize) -> Vec<&str> {
        let first = self.at(start);
        if let Some(words) = first
            .strip_prefix("%i")
            .or_else(|| first.strip_prefix("%w"))
        {
            let mut words = words.chars();
            words.next();
            words.next_back();
            return words.as_str().split_whitespace().collect();
        }
        let Some(end) = matches!(first, "[" | "{")
            .then(|| self.behind(start))
            .flatten()
        else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut item = start + 1;
        while item < end {
            if self.at(item) == "\n" {
                item += 1;
                continue;
            }
            names.extend(self.literal(item));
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
    fn given_names(&self, name: &str, at: usize) -> Vec<&str> {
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
                names.push(name);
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
            while matches!(self.at(at), ")" | "]") {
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
                                && self.at(index + 2) != ":"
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
    fn results(&self, spans: &Spans, facts: &mut Facts) {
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
            let Some(result) = self.result(from, to) else {
                continue;
            };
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

    fn result(&self, from: usize, to: usize) -> Option<String> {
        // `def self.open(path)`
        let mut body = from + 2;
        if self.at(body) == "." {
            body += 2;
        }
        if self.at(body) == "(" {
            body = self.behind(body)?;
        }
        if self.at(body) == "=" {
            return self.value(body + 1);
        }
        let mut last = to - 1;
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
        while start > body {
            if last - start > LONGEST_CALL {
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

    fn assignments(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        // Instance variables of a class: one type, whatever method sets it.
        let mut held: FastMap<(u32, &str), Option<String>> = FastMap::default();
        let mut readers: FastSet<(u32, &str)> = FastSet::default();
        let mut found: Vec<Binding> = Vec::new();
        // Parameters without a type, and the block of those that a block takes.
        let mut untyped: Vec<(usize, Option<usize>)> = Vec::new();
        let mut parameters: FastSet<(Option<u32>, &str)> = FastSet::default();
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
                if (named || subject)
                    && let Some(held) = self.held(at + if named { 5 } else { 1 })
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
            if !self.is_word(at) || !self.starts_statement(at) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            if matches!(word, "attr_reader" | "attr_accessor") {
                if let Some(class) = self.class_at(scopes, start, facts) {
                    let mut name = at + 1 + usize::from(self.at(at + 1) == "(");
                    while self.at(name) == ":" && self.is_word(name + 1) {
                        readers.insert((class, self.at(name + 1)));
                        name += 2;
                        while matches!(self.at(name), "," | "\n") {
                            name += 1;
                        }
                    }
                }
                continue;
            }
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
            if word.starts_with('@') {
                if let Some(class) = self.class_at(scopes, start, facts) {
                    // A path that begins with a local of the method means nothing outside of it.
                    let written = written
                        .filter(|written| written.starts_with(|ch: char| ch.is_ascii_uppercase()));
                    held.entry((class, word))
                        .and_modify(|known| {
                            if *known != written {
                                *known = None;
                            }
                        })
                        .or_insert(written);
                    continue;
                }
                if let Some(written) = written {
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
        let stated = subjects.clone().any(|at| {
            self.starts_statement(at)
                && (matches!(self.at(at + 1), "{" | "do")
                    || self.at(at + 1) == "(" && self.at(at + 2) == ":")
        });
        if !stated && subjects.next().is_some() {
            for (index, block) in self.blocks.iter().enumerate() {
                if let Some(class) = &block.described {
                    let mut binding = self.shared(block.open, "subject", class);
                    binding.line = self.tokens[block.open].line;
                    binding.visibility = Some(self.block_bytes(index as u32));
                    found.push(binding);
                }
            }
        }
        // A parameter without a type hides what else has its name.
        let typed: FastSet<&str> = found
            .iter()
            .chain(&facts.bindings)
            .map(|binding| binding.name.as_str())
            .collect();
        for (at, block) in untyped {
            if typed.contains(self.at(at)) {
                let hiding = facts::HIDING_BINDING.to_owned();
                found.push(match block {
                    Some(block) => self.block_parameter(scopes, at, block, hiding),
                    None => self.binding(scopes, at, hiding, false, None),
                });
            }
        }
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
        held.sort_unstable();
        for ((class, name), written) in held {
            let Some(written) = written else {
                continue;
            };
            facts.bindings.push(Binding {
                scope: Some(class),
                name: name.into(),
                type_name: written.as_str().into(),
                line: facts.symbols[class as usize].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: false,
            });
            if is_constant(&written)
                && name
                    .strip_prefix('@')
                    .is_some_and(|name| readers.contains(&(class, name)))
            {
                add_field(facts, class, &name[1..], written);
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

    /// All blocks and the innermost one around each token, in one pass.
    fn open_blocks(&self) -> (Vec<Block>, Vec<Option<u32>>) {
        let mut blocks: Vec<Block> = Vec::new();
        let mut inside = Vec::with_capacity(self.tokens.len());
        let mut open: Vec<Open> = Vec::new();
        let mut current: Option<u32> = None;
        for at in 0..self.tokens.len() {
            inside.push(current);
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
            open.push(match (word, repeats) {
                ("{", _) => Open::Brace(opened),
                (_, true) => Open::Loop,
                _ => Open::Word(opened),
            });
        }
        (blocks, inside)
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
        let hands = self.at(block.open + 1) == "|";
        if word == "new" && dotted {
            let (from, to) = (self.tokens[start].start, self.tokens[name - 1].start);
            let class = &self.text[from as usize..to as usize];
            return match class {
                "Class" => {
                    let first = name + 1 + usize::from(self.at(name + 1) == "(");
                    let above = (first < block.open).then(|| self.path(first)).flatten();
                    let above = above.map(|(path, _)| path).filter(|path| is_constant(path));
                    Object::Class(above.unwrap_or_else(|| self.mixed(index)))
                }
                "Module" => Object::Class(self.mixed(index)),
                "Struct" | "Proc" | "Thread" => Object::Same,
                _ if hands => Object::Same,
                _ if is_constant(class) => Object::Made(class.to_owned()),
                _ => Object::Unknown,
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
            Object::Unknown
        }
    }

    /// The object of the block, inside of the class that starts at `class`: the byte behind the
    /// start of a class that a block makes, and the class of the object.
    fn object_around(&self, block: u32, class: usize) -> Option<(u32, &str)> {
        let start = |index: u32| self.tokens[self.blocks[index as usize].open].start;
        let block = &self.blocks[block as usize];
        let foreign = block
            .foreign
            .filter(|&index| start(index) as usize >= class)?;
        let object = match &self.blocks[foreign as usize].object {
            Object::Same | Object::Unknown => "",
            Object::Made(class) | Object::Class(class) => class.as_str(),
        };
        let made = block.class.filter(|&index| start(index) as usize >= class);
        Some((made.map_or(0, |index| start(index) + 1), object))
    }

    fn block_bytes(&self, block: u32) -> std::ops::Range<u32> {
        let block = &self.blocks[block as usize];
        self.tokens[block.open].start..self.tokens[block.close].end
    }

    /// A name alone in a block is called on the object of the block. A method without a class
    /// belongs to its block.
    fn block_calls(&self, spans: &Spans, facts: &mut Facts) {
        // `let(:app) { .. }` is the test's own `app`.
        let mut held: FastSet<&str> = (0..self.tokens.len())
            .filter(|&at| {
                matches!(self.at(at), "let" | "let!" | "subject" | "subject!")
                    && self.at(at + 1) == "("
                    && self.at(at + 2) == ":"
            })
            .map(|at| self.at(at + 3))
            .collect();
        if self.blocks.iter().any(|block| block.described.is_some()) {
            held.insert("subject");
        }
        let calls = |reference: &facts::Ref| {
            reference.qualifier.is_none()
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && !reference
                    .name
                    .starts_with(|ch: char| ch.is_ascii_uppercase())
        };
        facts.refs.retain(|reference| {
            !calls(reference)
                || !matches!(reference.arity, 0 | NO_ARITY)
                || !held.contains(reference.name.as_str())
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

    /// The names of `attr_reader :rows`, `alias size count` and `def_delegators :@rows, :size`:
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
                    | "alias_method"
                    | "def_delegator"
                    | "def_delegators"
                    | "def_instance_delegator"
                    | "def_instance_delegators"
                    | "delegate"
            );
            if !(lists || word == "alias")
                || at < read
                || !self.is_keyword(at)
                || !self.starts_statement(at)
            {
                continue;
            }
            let mut end = self.line_end(at);
            while self.at(end - 1) == "," && end < self.tokens.len() {
                end = self.line_end(end + 1);
            }
            read = end;
            for name in at + 1..end {
                let symbol = self.at(name - 1) == ":" && self.joined(name - 1);
                if self.is_word(name) && (symbol || word == "alias" && name == at + 1) {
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
        let mut bind = |at: usize| {
            if self.is_word(at) {
                locals.insert((scopes.at(self.tokens[at].start as usize), self.at(at)));
            }
        };
        // Up to here every word is bound, and every `rescue` read.
        let (mut read, mut rescued) = (0, 0);
        for at in 0..self.tokens.len() {
            let before = at.checked_sub(1).map_or("", |before| self.at(before));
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
                    at + 1..end.unwrap_or(at + 1)
                }
                ">" if before == "-" && self.at(at + 1) == "(" => {
                    at + 1..self.behind(at + 1).unwrap_or(at + 1)
                }
                ">" if before == "-" => {
                    let end = (at + 1..self.tokens.len())
                        .find(|&end| matches!(self.at(end), "{" | "do" | "\n"));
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
                        bind(name);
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
            bound.for_each(&mut bind);
        }
        locals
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
        if methods.is_empty() {
            return;
        }
        let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        let locals = self.locals(scopes);
        let mut found = Vec::new();
        for at in 0..self.tokens.len() {
            let name = self.at(at);
            if !self.is_word(at) || !methods.contains(name) {
                continue;
            }
            let before = at.checked_sub(1).map_or("", |before| self.at(before));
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
        if let Some(value) = path.strip_suffix(".tap") {
            return Some(type_of(value));
        }
        Some(format!("{}{path}()", facts::YIELD_PREFIX))
    }

    fn class_at(&self, scopes: &Scopes<'_>, byte: usize, facts: &Facts) -> Option<u32> {
        let mut scope = scopes.at(byte)?;
        while !facts.symbols[scope as usize].kind().is_type() {
            scope = facts.symbols[scope as usize].parent?;
        }
        Some(scope)
    }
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
        let started = std::time::Instant::now();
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
        ] {
            read(&text.repeat(20_000));
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A\n  attr_reader :b\n  def c(d) = E.new(d)\n  def f(*g, &h)\n    @b ||= E::F.new g, h do |i|\n      return self if i&.j\n    end\n    x = %w[a b].k(\"#{l}\")\n    m\n      .n { o }\n  end\nend\n";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
