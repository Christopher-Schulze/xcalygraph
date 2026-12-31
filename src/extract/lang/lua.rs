//! Lua: `local function` is private, `require` paths as imports; `.toc` file lists.

use super::Pack;
use crate::domain::facts::{self, Facts, Import};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{self, Hooks, ImportExpansion};

#[cfg(grammar_patched_lua)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::lua()
}

#[cfg(not(grammar_patched_lua))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_lua::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Lua,
    language,
    query: include_str!("../queries/lua.scm"),
    hooks: Hooks {
        exported: |definition| {
            let text = definition.text.trim_start();
            !text.starts_with("local") && !text.starts_with("const ")
        },
        signature_prefix: |_, _| "",
        flags: |_, _| 0,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin: |name| {
            matches!(
                name,
                "print"
                    | "require"
                    | "pairs"
                    | "ipairs"
                    | "type"
                    | "tostring"
                    | "tonumber"
                    | "error"
                    | "assert"
                    | "pcall"
                    | "select"
                    | "setmetatable"
                    | "getmetatable"
                    | "rawget"
                    | "rawset"
                    | "next"
            )
        },
    },
};

/// The end of the parameters of `M.open = function(a) .. end`, of a field or a local that holds a
/// function.
pub fn head_end(node: tree_sitter::Node) -> Option<usize> {
    if !matches!(
        node.kind(),
        "assignment_statement" | "variable_declaration" | "field"
    ) {
        return None;
    }
    let mut value = node;
    while value.kind() != "function_definition" {
        value = value.named_child(value.named_child_count().checked_sub(1)? as u32)?;
    }
    value
        .child_by_field_name("parameters")
        .map(|parameters| parameters.end_byte())
}

/// A value that a name gets, as far as later uses of the name depend on it.
#[derive(Clone, Copy)]
pub(in crate::extract) enum Given<'a> {
    Name(&'a str),
    /// `row.open`
    Member(&'a str, &'a str),
    /// `require "rows"`
    Loaded(&'a str),
    /// `require("rows").open`
    LoadedMember(&'a str, &'a str),
    /// `Row(1)`
    Made(&'a str),
    /// `rows.new(1)`
    MadeMember(&'a str, &'a str),
    /// `require("rows").new(1)`
    MadeLoaded(&'a str, &'a str),
    /// `pcall(require, "rows")`, which gives the module to the second name.
    Tried(&'a str),
    /// `{ __index = Row }`
    Indexed(&'a str),
    /// `setmetatable({}, Row)` or `setmetatable({}, { __index = Row })`: an object of `Row`.
    Object(&'a str),
    /// `setmetatable({}, require "rows")`
    ObjectOf(&'a str),
    /// `row:open()`: what a method gives back, as a rule the object, and the method.
    Kept(&'a str, &'a str),
    /// The same behind `Row(1)`, `rows.new(1)` and `require("rows").new(1)`.
    Chain(&'a str),
    ChainMember(&'a str, &'a str),
    ChainLoaded(&'a str, &'a str),
    /// `rows[key]`
    Entry(&'a str),
    /// `rows[key] or others[key]`
    Entries(&'a str, &'a str),
    /// `rows or require "rows"`
    Default(&'a str),
    /// `require "rows"(1)`: what the function gives that the module is.
    Called(&'a str),
    /// `require(path .. ".rows")` with the path of the file itself.
    Beside(&'a str),
    Function,
    Other,
}

/// What a method of a value gives back.
pub(in crate::extract) fn method_of<'a>(object: Given<'a>, method: &'a str) -> Given<'a> {
    match object {
        Given::Name(name) | Given::Kept(name, _) => Given::Kept(name, method),
        made => call_of(made),
    }
}

/// What a call of a value gives back that is no name: `Row(1)("a")`.
pub(in crate::extract) fn call_of(object: Given<'_>) -> Given<'_> {
    match object {
        Given::Loaded(spec) => Given::Called(spec),
        Given::Made(name) => Given::Chain(name),
        Given::MadeMember(table, field) => Given::ChainMember(table, field),
        Given::MadeLoaded(spec, field) => Given::ChainLoaded(spec, field),
        Given::Kept(..) | Given::Chain(_) | Given::ChainMember(..) | Given::ChainLoaded(..) => {
            object
        }
        _ => Given::Other,
    }
}

/// `first or second`
pub(in crate::extract) fn either<'a>(first: Given<'a>, second: Given<'a>) -> Given<'a> {
    match (first, second) {
        (Given::Entry(first), Given::Entry(second)) => Given::Entries(first, second),
        (_, Given::Loaded(spec)) => Given::Default(spec),
        _ => Given::Other,
    }
}

/// Whether the name at this byte is called with a colon; `::again:: open()` stands behind a label.
pub(in crate::extract) fn calls_method(source: &[u8], name: usize) -> bool {
    source
        .get(..name)
        .map(<[u8]>::trim_ascii_end)
        .is_some_and(|before| before.ends_with(b":") && !before.ends_with(b"::"))
}

/// `rows` of `(path .. ".rows")` behind `require`, if the file made `path` from its own name:
/// `local path = (...):gsub("%.init$", "")`.
pub(in crate::extract) fn beside<'a>(source: &'a str, arguments: &'a str) -> Option<&'a str> {
    /// The name of a file is taken apart at its start.
    const HEAD: usize = 16 * 1024;
    let inside = arguments.trim().strip_prefix('(')?;
    let (path, rest) = inside.split_once("..")?;
    let rest = rest.trim_start();
    let quote = rest.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
    let (module, end) = rest[1..].split_once(quote)?;
    let module = module.trim_start_matches(['.', '/']);
    let plain = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    };
    if !plain(module) || !end.trim_start().starts_with(')') {
        return None;
    }
    let mut end = source.len().min(HEAD);
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let head = &source[..end];
    let mut path = path.trim();
    for _ in 0..3 {
        let word = |ch: char| ch.is_alphanumeric() || ch == '_';
        if path.is_empty() || !path.chars().all(word) {
            return None;
        }
        let value = head.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix("local ")?.trim_start();
            let rest = rest.strip_prefix(path)?.trim_start().strip_prefix('=')?;
            Some(rest.trim())
        })?;
        if value.trim_start_matches(['(', ' ']).starts_with("...") {
            return Some(module);
        }
        path = &value[..value.find(|ch| !word(ch)).unwrap_or(value.len())];
    }
    None
}

/// What the name at `index` gets from the values behind `=`.
pub(in crate::extract) fn given_at<'a>(
    value: impl Fn(usize) -> Option<Given<'a>>,
    index: usize,
) -> Given<'a> {
    match value(index) {
        Some(Given::Tried(_)) => Given::Other,
        Some(given) => given,
        // `local ok, rows = pcall(require, "rows")`
        None => match index.checked_sub(1).and_then(value) {
            Some(Given::Tried(spec)) => Given::Loaded(spec),
            _ => Given::Other,
        },
    }
}

/// What gets a value: the left side of `=` or the name of a function.
#[derive(Clone, Copy)]
pub(in crate::extract) enum Target<'a> {
    Name(&'a str),
    /// `table.field`, with the table when it is a plain name.
    Member(Option<&'a str>, &'a str),
    Other,
}

/// What a file does to its names, in the order of the scopes; the numbers are source bytes.
pub(in crate::extract) enum Step<'a> {
    /// `function name`, in front of its [`Step::Function`].
    Declared {
        start: usize,
        name_end: usize,
        local: bool,
        target: Target<'a>,
    },
    /// The start of a function, and its end.
    Function(usize),
    FunctionEnd(usize),
    /// `return row`, except for `nil` and `false`.
    Returned(Given<'a>),
    /// `if` and `while`
    Branch,
    BranchEnd(usize),
    /// The start of `elseif` (false) or `else` (true).
    Arm(usize, bool),
    /// `for` and `repeat`, which hold names of their own.
    Loop,
    LoopEnd(usize),
    /// The statements of a body, except those of `repeat`.
    Block,
    BlockEnd(usize),
    /// Parameters or the names of `for .. in`, and the end of their list or head.
    Names(smallvec::SmallVec<[&'a str; 4]>, usize),
    /// The name of `for i = 1, 2`, and the end of that head.
    Counter(&'a str, usize),
    Assign {
        start: usize,
        end: usize,
        local: bool,
        pairs: smallvec::SmallVec<[(Target<'a>, Given<'a>); 1]>,
        /// The names that the call got which is the last value.
        tables: smallvec::SmallVec<[&'a str; 4]>,
    },
    /// A call as a statement, with the names that it got.
    Called {
        end: usize,
        given: Given<'a>,
        tables: smallvec::SmallVec<[&'a str; 4]>,
    },
    /// `__call = function() .. end` of a table, behind the function.
    Callable,
}

/// Binds the uses of a file that was read without a syntax tree. `returned` is the start of the
/// `return` that ends the file and the name behind it.
pub(in crate::extract) fn bind<'a>(
    source: &'a [u8],
    parsed: &'a mut engine::Parsed,
    returned: Option<(usize, Option<&'a str>)>,
    steps: Vec<Step<'a>>,
) {
    if let Some((start, _)) = returned {
        mark_returned_functions(parsed, start);
    }
    let end = returned.map(|(start, _)| start);
    let returned = returned.and_then(|(_, name)| name);
    let Some(mut pass) = Scopes::new(source, parsed, returned, end) else {
        return;
    };
    let mut frames = Vec::new();
    for step in steps {
        match step {
            Step::Declared {
                start,
                name_end,
                local,
                target,
            } => pass.declared(start, name_end, local, target),
            Step::Function(start) => {
                pass.advance(start);
                pass.enter(start);
                pass.flow.enter();
                frames.push(pass.locals.len());
            }
            Step::Branch => pass.flow.enter(),
            Step::Arm(start, last) => {
                pass.advance(start);
                pass.flow.next_arm(last);
            }
            Step::Loop => {
                pass.flow.enter();
                frames.push(pass.locals.len());
            }
            Step::Block => frames.push(pass.locals.len()),
            Step::BranchEnd(end) => {
                pass.advance(end);
                pass.flow.path.pop();
            }
            Step::BlockEnd(end) | Step::LoopEnd(end) | Step::FunctionEnd(end) => {
                pass.advance(end);
                if let Some(start) = frames.pop() {
                    pass.leave(start);
                }
                if !matches!(step, Step::BlockEnd(_)) {
                    pass.flow.path.pop();
                }
                if matches!(step, Step::FunctionEnd(_)) {
                    pass.exit(end);
                }
            }
            Step::Returned(given) => pass.returns(given),
            Step::Names(names, end) => {
                pass.advance(end);
                pass.parameters(&names);
            }
            Step::Counter(name, end) => {
                pass.advance(end);
                pass.local(name, Name::default());
            }
            Step::Assign {
                start,
                end,
                local,
                pairs,
                tables,
            } => pass.assign(start, end, local, &pairs, &tables),
            Step::Called { end, given, tables } => pass.called(end, given, &tables),
            Step::Callable => pass.callable(),
        }
    }
    pass.advance(source.len());
    pass.leave(0);
    pass.finish();
}

/// The table that a file returns names its functions for others, not for the file itself.
fn mark_returned_functions(parsed: &mut engine::Parsed, returned: usize) {
    let first = parsed.spans.partition_point(|&(start, _)| start < returned);
    for symbol in parsed.facts.symbols.iter_mut().skip(first) {
        if symbol.parent.is_none()
            && symbol.kind() == facts::SymKind::Fn
            && symbol
                .signature
                .strip_prefix(symbol.name.as_str())
                .is_some_and(|rest| rest.starts_with(" = function"))
        {
            symbol.signature = format!("{{ {} }}", symbol.signature).into();
        }
    }
}

/// Visit binding boundaries in source order using the existing parse tree.
/// Only uses of lexical locals need a stored fact. The variable stack dies here.
pub fn scope_bindings(
    source: &[u8],
    root: tree_sitter::Node,
    parsed: &mut engine::Parsed,
    _: bool,
) {
    let returned = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|n| n.kind() == "return_statement")
        .and_then(|n| n.named_child(0))
        .and_then(|values| values.named_child(0))
        .filter(|id| id.kind() == "identifier")
        .and_then(|id| id.utf8_text(source).ok());
    let returns = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|last| last.kind() == "return_statement");
    if let Some(last) = returns {
        mark_returned_functions(parsed, last.start_byte());
    }
    let end = returns.map(|last| last.start_byte());
    let Some(mut pass) = Scopes::new(source, parsed, returned, end) else {
        return;
    };
    let mut cursor = root.walk();
    let mut frames = vec![("chunk", 0)];
    let mut path = Vec::new();
    let mut functions = memchr::memmem::find_iter(source, b"function").peekable();
    loop {
        let node = cursor.node();
        let kind = node.kind();
        let parent = path.last().copied().unwrap_or("chunk");
        if kind == "function_declaration" {
            pass.function(node);
        }
        if matches!(kind, "function_definition" | "function_declaration") {
            pass.advance(node.start_byte());
            pass.enter(node.start_byte());
        }
        if branches(kind) {
            pass.flow.enter();
        } else if matches!(kind, "elseif_statement" | "else_statement") {
            pass.advance(node.start_byte());
            pass.flow.next_arm(kind == "else_statement");
        }
        match kind {
            "block" if parent == "repeat_statement" => {}
            "block"
            | "repeat_statement"
            | "function_definition"
            | "function_declaration"
            | "for_statement" => {
                frames.push((kind, pass.locals.len()));
            }
            "parameters" => pass.names(node, node.end_byte()),
            _ => {}
        }
        // Only statements can bind names. Expressions need a visit only
        // when they contain a function literal. Consume the byte hints once.
        let descend = match kind {
            "chunk"
            | "block"
            | "function_definition"
            | "function_declaration"
            | "if_statement"
            | "elseif_statement"
            | "else_statement"
            | "while_statement"
            | "repeat_statement"
            | "do_statement"
            | "for_statement"
            | "ERROR" => true,
            "parameters" | "comment" | "string" | "identifier" | "variable_list" => false,
            _ if node.is_named() && node.child_count() != 0 => {
                while functions
                    .next_if(|&offset| offset < node.start_byte())
                    .is_some()
                {}
                functions
                    .peek()
                    .is_some_and(|&offset| offset < node.end_byte())
            }
            _ => false,
        };
        if descend && cursor.goto_first_child() {
            path.push(kind);
            continue;
        }
        loop {
            let finished = cursor.node();
            let kind = finished.kind();
            // The initializer (including any nested function) sees the old bindings.
            match kind {
                "variable_declaration" => pass.assignment(finished, true),
                "assignment_statement" if path.last() != Some(&"variable_declaration") => {
                    pass.assignment(finished, false)
                }
                "return_statement" => {
                    if let Some(given) = pass.given_back(finished) {
                        pass.returns(given);
                    }
                }
                "function_call" if matches!(path.last(), None | Some(&("chunk" | "block"))) => {
                    let (given, tables) = (pass.given(finished), pass.handed(finished));
                    pass.called(finished.end_byte(), given, &tables);
                }
                "field" if pass.names_call(finished) => pass.callable(),
                "for_numeric_clause" => {
                    if let Some(name) = finished.child_by_field_name("name") {
                        pass.advance(finished.end_byte());
                        if let Some(name) = pass.identifier(name) {
                            pass.local(name, Name::default());
                        }
                    }
                }
                "for_generic_clause" => {
                    if let Some(names) = finished.named_child(0) {
                        pass.names(names, finished.end_byte());
                    }
                }
                _ => {}
            }
            if frames.last().is_some_and(|&(owner, _)| owner == kind)
                && let Some((_, start)) = frames.pop()
            {
                pass.advance(finished.end_byte());
                pass.leave(start);
            }
            if branches(kind) {
                pass.advance(finished.end_byte());
                pass.flow.path.pop();
                if matches!(kind, "function_definition" | "function_declaration") {
                    pass.exit(finished.end_byte());
                }
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                pass.finish();
                return;
            }
            path.pop();
        }
    }
}

fn branches(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "while_statement"
            | "for_statement"
            | "repeat_statement"
            | "function_definition"
            | "function_declaration"
    )
}

enum Capture {
    Use(usize),
    Write(Name),
}

struct Local<'a> {
    name: &'a str,
    previous: Option<usize>,
    value: Name,
    captures: Vec<Capture>,
    parameter: bool,
    /// The place of a parameter of the function that the module is.
    argument: Option<usize>,
    /// The method calls on a parameter of which nothing else is known.
    methods: Vec<usize>,
    depth: usize,
    pending: Vec<Pending>,
}

struct Branch {
    depth: usize,
    // At each else or elseif, the first possible child branch of that arm.
    splits: Vec<usize>,
    complete: bool,
}

struct Pending {
    id: usize,
    arm: usize,
    prior: Name,
    choices: String,
    written: usize,
}

impl Pending {
    fn finish(&mut self, value: &mut Name) {
        if self.arm != 0 {
            self.written += 1;
            merge_choices(&mut self.choices, value);
            *value = self.prior;
            self.arm = 0;
        }
    }
}

#[derive(Default)]
struct Flow {
    path: Vec<usize>,
    branches: Vec<Branch>,
}

impl Flow {
    fn enter(&mut self) {
        self.path.push(self.branches.len());
        self.branches.push(Branch {
            depth: self.path.len(),
            splits: Vec::new(),
            complete: false,
        });
    }

    fn next_arm(&mut self, complete: bool) {
        if let Some(&id) = self.path.last() {
            let next = self.branches.len();
            self.branches[id].splits.push(next);
            self.branches[id].complete = complete;
        }
    }

    // Merge on access. Propagating every assigned variable up every nesting
    // level would multiply writes by depth. A pending write spans untouched
    // ancestors in one jump. Branch IDs increase in preorder, so the active
    // prefix preceding a finished branch is its common ancestry with this use.
    fn settle(&self, local: &mut Local) {
        while let Some(last) = local.pending.last_mut() {
            let id = last.id;
            let branch = &self.branches[id];
            if self.path.get(branch.depth - 1) == Some(&id) {
                if last.arm != branch.splits.len() + 1 {
                    last.finish(&mut local.value);
                }
                break;
            }
            let Some(mut pending) = local.pending.pop() else {
                break;
            };
            pending.finish(&mut local.value);
            let common = self.path.partition_point(|&active| active < id);
            let parent = local
                .pending
                .last()
                .map_or(local.depth, |p| self.branches[p.id].depth);
            let depth = common.max(parent);
            // Any skipped enclosing condition can leave the variable untouched.
            if depth + 1 < branch.depth
                || !branch.complete
                || pending.written != branch.splits.len() + 1
            {
                merge_choices(&mut pending.choices, &pending.prior);
            }
            local.value = pending.choices.into();
            if depth == local.depth {
                if !local.captures.is_empty() {
                    local.captures.push(Capture::Write(local.value));
                }
                break;
            }
            let outer = if common > parent {
                self.path[depth - 1]
            } else if let Some(previous) = local.pending.last() {
                previous.id
            } else {
                break;
            };
            let arm = self.branches[outer]
                .splits
                .partition_point(|&start| start <= id)
                + 1;
            local.mark(outer, arm, pending.prior);
        }
    }
}

impl Local<'_> {
    fn mark(&mut self, id: usize, arm: usize, prior: Name) {
        if let Some(p) = self.pending.last_mut().filter(|p| p.id == id) {
            p.arm = arm;
        } else {
            self.pending.push(Pending {
                id,
                arm,
                prior,
                choices: String::new(),
                written: 0,
            });
        }
    }
}

/// The methods of a parameter that tell its table apart from others.
const METHODS: usize = 8;

/// A function whose body is read.
struct Open {
    start: usize,
    /// Its parameters are read.
    taken: bool,
    /// The number of locals around it.
    locals: usize,
    /// How calls name it: `#3`, `open` or `M.open`; empty for a function without a name yet.
    name: Name,
    /// The object that every `return` so far gives back, empty for anything else.
    gives: Option<Name>,
    /// The tables of which it gives back an entry, `[rows]`.
    entries: String,
}

struct Scopes<'a> {
    source: &'a [u8],
    refs: &'a mut [facts::Ref],
    symbols: &'a mut [facts::Symbol],
    returned: Option<&'a str>,
    /// Where the `return` starts that ends the file.
    end: Option<usize>,
    /// The start and the name of the outermost functions with the name that they give back.
    given_back: Vec<(usize, Name, &'a str)>,
    /// The file declares a function `unpack` itself.
    unpacks: bool,
    identities: &'a mut Option<Box<[facts::SourceIdentity]>>,
    /// What the file assigns to members, `?` for anything but one function.
    members: Vec<(String, String)>,
    position: usize,
    spans: &'a [(usize, usize)],
    symbol: usize,
    active: crate::domain::hash::FastMap<&'a str, Option<usize>>,
    locals: Vec<Local<'a>>,
    flow: Flow,
    closures: Vec<Open>,
    /// The name of the function that starts next.
    declaring: Name,
    /// The end of the last function without a name, and what it gives back.
    finished: Option<(usize, Name)>,
    /// The object that a function gives back, `(=Row)`, per name of the function.
    results: crate::domain::hash::FastMap<Name, Name>,
    /// The tables of which a function gives back an entry, per name and last name of the function.
    entries: crate::domain::hash::FastMap<Name, String>,
    /// The entries that a field of any object gets.
    fields: crate::domain::hash::FastMap<&'a str, String>,
    /// The tables for which the file declares functions, and the names of these functions.
    tables: crate::domain::hash::FastSet<&'static str>,
    functions: crate::domain::hash::FastSet<&'static str>,
    /// What the last `__call` of a table gives back.
    call: Option<Name>,
    /// The lines of [`facts::SourceIdentityKind::LuaTables`] per table.
    classes: crate::domain::hash::FastMap<&'a str, Vec<String>>,
    /// The same for `class.Row(Base)`, which counts if the file uses `Row`.
    declared: crate::domain::hash::FastMap<&'a str, Vec<String>>,
}

impl<'a> Scopes<'a> {
    /// `None` when the file uses and returns no name.
    fn new(
        source: &'a [u8],
        parsed: &'a mut engine::Parsed,
        returned: Option<&'a str>,
        end: Option<usize>,
    ) -> Option<Self> {
        let facts = &mut parsed.facts;
        if facts.refs.is_empty() && end.is_none() {
            return None;
        }
        facts.refs.sort_by_key(|reference| reference.byte);
        let unpacks = facts.symbols.iter().any(|symbol| symbol.name == *"unpack");
        let owned = facts.symbols.iter().filter(|it| it.kind().is_callable());
        let owned =
            owned.filter_map(|it| Some((table_of(it.signature.as_str(), &it.name)?, it.name)));
        let (tables, functions) = owned.map(|(table, name)| (table, name.as_str())).unzip();
        Some(Scopes {
            unpacks,
            tables,
            functions,
            entries: crate::domain::hash::FastMap::default(),
            fields: crate::domain::hash::FastMap::default(),
            call: None,
            classes: crate::domain::hash::FastMap::default(),
            declared: crate::domain::hash::FastMap::default(),
            source,
            refs: &mut facts.refs,
            symbols: &mut facts.symbols,
            returned,
            end,
            given_back: Vec::new(),
            identities: &mut facts.source_identities,
            members: Vec::new(),
            position: 0,
            spans: &parsed.spans,
            symbol: 0,
            active: crate::domain::hash::FastMap::default(),
            locals: Vec::new(),
            flow: Flow::default(),
            closures: Vec::new(),
            declaring: Name::default(),
            finished: None,
            results: crate::domain::hash::FastMap::default(),
        })
    }

    fn finish(mut self) {
        let tables = self.table_lines();
        let Scopes {
            identities,
            members,
            ..
        } = self;
        // A member that gets another value elsewhere keeps both lines and names no function.
        let functions: crate::domain::hash::FastSet<&str> = members
            .iter()
            .filter(|(_, value)| value != "?")
            .map(|(member, _)| member.as_str())
            .collect();
        let members: String = members
            .iter()
            .filter(|(member, _)| functions.contains(member.as_str()))
            .map(|(member, value)| format!("{member}\t{value}\n"))
            .collect();
        let lines = [
            (facts::SourceIdentityKind::LuaMembers, members),
            (facts::SourceIdentityKind::LuaTables, tables),
        ];
        if lines.iter().all(|(_, lines)| lines.is_empty()) {
            return;
        }
        let mut known = identities.take().unwrap_or_default().into_vec();
        for (kind, identity) in lines {
            if !identity.is_empty() {
                known.push(facts::SourceIdentity {
                    kind,
                    index: 0,
                    identity,
                });
            }
        }
        known.sort_by_key(|identity| (identity.kind, identity.index));
        *identities = Some(known.into_boxed_slice());
    }

    fn table_lines(&mut self) -> String {
        if !self.declared.is_empty() {
            let mut used = crate::domain::hash::FastSet::<&str>::default();
            for reference in self.refs.iter() {
                used.insert(
                    reference
                        .qualifier
                        .map_or(reference.name.as_str(), |it| it.as_str()),
                );
                if let Some(made) = reference.qualifier.and_then(|it| {
                    let value = it.as_str().strip_prefix(facts::LUA_LOCAL_PREFIX)?;
                    value.strip_prefix('(')?.split(['.', ')', '~']).next()
                }) {
                    used.insert(made);
                }
            }
            for (table, lines) in std::mem::take(&mut self.declared) {
                if self.tables.contains(table) || used.contains(table) {
                    self.classes.entry(table).or_default().extend(lines);
                }
            }
        }
        let mut known: Vec<(&&str, &Vec<String>)> = self.classes.iter().collect();
        known.sort_unstable_by_key(|(table, _)| **table);
        let lines = known
            .into_iter()
            .flat_map(|(table, lines)| lines.iter().map(move |line| format!("{table}\t{line}\n")));
        // Two functions of one name that give back different things say nothing.
        let mut gives = crate::domain::hash::FastMap::<&str, Name>::default();
        for (function, object) in &self.results {
            let name = function.as_str().rsplit('.').next().unwrap_or_default();
            let known = gives.entry(name).or_insert(*object);
            if *known != *object {
                *known = Name::default();
            }
        }
        let mut gives: Vec<(&str, Name)> = gives
            .into_iter()
            .filter(|(name, object)| !name.starts_with('#') && !object.is_empty())
            .collect();
        gives.sort_unstable();
        let gives = gives
            .iter()
            .map(|(name, object)| format!("{name}\tg\t{object}\n"));
        let returned = self.returned.map(|table| format!("{table}\tr\t\n"));
        // What a call of the module gives, if the module is a function.
        let mut inner: Vec<&str> = self
            .given_back
            .iter()
            .filter(|(start, function, _)| match self.returned {
                Some(returned) => *function == *returned,
                None => function.is_empty() && self.end.is_some_and(|end| *start >= end),
            })
            .map(|&(.., name)| name)
            .collect();
        inner.dedup();
        let inner = match inner.as_slice() {
            [name] => Some(format!("{name}\tq\t\n")),
            _ => None,
        };
        let heads = returned.into_iter().chain(inner);
        heads.chain(gives).chain(lines).collect()
    }

    /// Notes what made a table: `Row = class(Base)`, `Row = setmetatable({}, { __index = Base })`.
    fn table_lines_of(
        &mut self,
        name: &str,
        made: &str,
        tables: &[&'a str],
        call: Option<Name>,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let inside = made
            .strip_prefix('(')
            .and_then(|made| made.strip_suffix(')'));
        match inside.map(|made| (made, made.strip_prefix('='))) {
            Some((_, Some(base))) => lines.push(format!("p\t{base}")),
            Some((maker, None)) => lines.push(format!("m\t{maker}")),
            None => {}
        }
        for &table in tables.iter().filter(|table| **table != name) {
            let value = self.value(Given::Name(table));
            let line = if value.starts_with('@') {
                format!("p\t{value}")
            } else if self.tables.contains(table) || self.classes.contains_key(table) {
                format!("p\t{table}")
            } else {
                continue;
            };
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        lines.extend(call.map(|object| format!("c\t{object}")));
        lines
    }

    fn note_table(&mut self, name: &'a str, made: &str, tables: &[&'a str], call: Option<Name>) {
        let lines = self.table_lines_of(name, made, tables, call);
        let known = self.classes.entry(name).or_default();
        for line in lines {
            if !known.contains(&line) {
                known.push(line);
            }
        }
    }

    /// `__call = function() .. end` just ended.
    fn callable(&mut self) {
        let gives = self.finished.take().map(|(_, gives)| gives);
        self.call = gives.filter(|gives| !gives.is_empty());
    }

    /// A call as a statement: `class(Base, nil, Row)`, `class.Row(Base)`, `setmetatable(Row, Base)`.
    fn called(&mut self, end: usize, given: Given<'a>, tables: &[&'a str]) {
        self.advance(end);
        let call = self.call.take();
        let made = match given {
            Given::Object(_) | Given::ObjectOf(_) => {
                if let &[name, ref others @ ..] = tables {
                    let made = self.value(given);
                    self.note_table(name, &made, others, call);
                }
                return;
            }
            Given::Made("setmetatable") => {
                if let (Some(&name), true) = (tables.first(), call.is_some()) {
                    self.note_table(name, "", &[], call);
                }
                return;
            }
            Given::Made(_) | Given::MadeMember(..) | Given::MadeLoaded(..) => self.value(given),
            _ => return,
        };
        if !made.starts_with("(@") && !made.starts_with("(#") {
            return;
        }
        for &name in tables {
            if self.tables.contains(name) {
                self.note_table(name, &made, tables, None);
            }
        }
        if let Given::MadeMember(owner, field) = given {
            let module = self.value(Given::Name(owner));
            if module.starts_with('@')
                && module.ends_with('/')
                && !self.declared.contains_key(field)
            {
                let lines = self.table_lines_of(field, &format!("({module})"), tables, None);
                self.declared.insert(field, lines);
            }
        }
    }

    /// The names that a call gets, also as values of the fields of a table.
    fn handed(&self, call: tree_sitter::Node) -> smallvec::SmallVec<[&'a str; 4]> {
        let mut names = smallvec::SmallVec::new();
        let method = call
            .child_by_field_name("name")
            .is_none_or(|callee| callee.kind() == "method_index_expression");
        let arguments = call.child_by_field_name("arguments").filter(|_| !method);
        for argument in arguments.map(parts).unwrap_or_default() {
            if argument.kind() == "table_constructor" {
                names.extend(parts(argument).into_iter().filter_map(|field| {
                    self.identifier(field.child_by_field_name("name")?)?;
                    self.identifier(field.child_by_field_name("value")?)
                }));
            } else {
                names.extend(self.identifier(argument));
            }
        }
        names
    }

    /// `__call = function() .. end`
    fn names_call(&self, field: tree_sitter::Node) -> bool {
        let name = field.child_by_field_name("name");
        let value = field.child_by_field_name("value");
        name.is_some_and(|name| self.identifier(name) == Some("__call"))
            && value.is_some_and(|value| value.kind() == "function_definition")
    }

    fn enter(&mut self, start: usize) {
        self.closures.push(Open {
            start,
            taken: false,
            locals: self.locals.len(),
            name: std::mem::take(&mut self.declaring),
            gives: None,
            entries: String::new(),
        });
    }

    fn exit(&mut self, end: usize) {
        let Some(open) = self.closures.pop() else {
            return;
        };
        let gives = open.gives.unwrap_or_default();
        if !open.entries.is_empty() && !open.name.is_empty() {
            let last = open.name.as_str().rsplit('.').next().unwrap_or_default();
            for name in [open.name, Name::from(last)] {
                merge_choices(self.entries.entry(name).or_default(), &open.entries);
            }
        }
        if open.name.is_empty() {
            self.finished = Some((end, gives));
        } else {
            self.note_result(open.name, gives);
        }
    }

    /// Two functions of one name that give back different things say nothing.
    fn note_result(&mut self, function: Name, gives: Name) {
        self.results
            .entry(function)
            .and_modify(|known| {
                if *known != gives {
                    *known = Name::default();
                }
            })
            .or_insert(gives);
    }

    fn returns(&mut self, given: Given<'a>) {
        self.call = None;
        if self.closures.is_empty() {
            return;
        }
        // `return function() local shop = {} .. return shop end`
        if let (Given::Name(name), [open]) = (given, self.closures.as_slice()) {
            self.given_back.push((open.start, open.name, name));
        }
        let value = self.value(given);
        let object = match value.split_once('=') {
            _ if value.starts_with("(@") => value,
            Some((_, class)) if value.starts_with('(') => format!("(={class}").into(),
            _ => self.own_object(&value).unwrap_or_default(),
        };
        if let Some(open) = self.closures.last_mut() {
            entries_in(&value, &mut open.entries);
            open.gives = Some(match open.gives {
                Some(known) if known != object => Name::default(),
                _ => object,
            });
        }
    }

    /// `(=Row)` of `(Row)` when the file knows `Row` as a table.
    fn own_object(&self, value: &str) -> Option<Name> {
        let made = value.strip_prefix('(')?.strip_suffix(')')?;
        let table = made.trim_end_matches('~');
        let known = self.tables.contains(table) || self.classes.contains_key(table);
        known.then(|| format!("(={made})").into())
    }

    /// The first value of a `return`, unless it is `nil` or `false`.
    fn given_back(&self, node: tree_sitter::Node) -> Option<Given<'a>> {
        let list = *parts(node).first()?;
        let value = *parts(list).first()?;
        (!matches!(value.kind(), "nil" | "false")).then(|| self.given(value))
    }

    fn advance(&mut self, boundary: usize) {
        while let Some(reference) = self.refs.get_mut(self.position) {
            if reference.byte as usize >= boundary {
                break;
            }
            let position = self.position;
            self.position += 1;
            if let Some(receiver) = reference.qualifier {
                if let Some(&Some(index)) = self.active.get(receiver.as_str()) {
                    let local = &mut self.locals[index];
                    self.flow.settle(local);
                    if let Some(place) = local.argument.filter(|_| local.value.is_empty())
                        && !calls_method(self.source, reference.byte as usize)
                    {
                        reference.qualifier = Some(
                            format!("{}@%{place}/{}", facts::LUA_LOCAL_PREFIX, reference.name)
                                .into(),
                        );
                    } else if local.parameter
                        && local.value.is_empty()
                        && receiver != *"self"
                        && calls_method(self.source, reference.byte as usize)
                    {
                        local.methods.push(position);
                        reference.qualifier = Some(Name::from(facts::LUA_LOCAL_PREFIX));
                    } else if local.parameter && local.value.is_empty() && local.previous.is_some()
                    {
                        reference.qualifier = Some(Name::from(facts::LUA_LOCAL_PREFIX));
                    } else if local.value.starts_with('(')
                        && self.tables.contains(receiver.as_str())
                    {
                        // `Row.open()` behind `local Row = class(Base)`: the table by its name.
                    } else if local.value.starts_with('(')
                        || local.value.starts_with('@') && local.value.ends_with('/')
                    {
                        reference.qualifier = Some(
                            format!(
                                "{}{}{}",
                                facts::LUA_LOCAL_PREFIX,
                                local.value,
                                reference.name
                            )
                            .into(),
                        );
                    } else if let Some(choices) = member_of_each(&local.value, &reference.name) {
                        reference.qualifier =
                            Some(format!("{}{choices}", facts::LUA_LOCAL_PREFIX).into());
                    }
                } else if let Some((head, _)) = receiver.as_str().split_once(':')
                    && let Some(&Some(index)) = self.active.get(head.trim_end())
                {
                    // `parser:option("-a"):args(1)` behind `local parser = cli.new()`
                    let local = &mut self.locals[index];
                    self.flow.settle(local);
                    if local.value.starts_with('(') {
                        let object = kept(&local.value);
                        reference.qualifier = Some(
                            format!("{}{object}{}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                        );
                    }
                } else if let Some((head, table)) = receiver.as_str().split_once('.')
                    && !table.is_empty()
                    && table
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    && let Some(&Some(index)) = self.active.get(head)
                {
                    // `shop.Row:open()` behind `local shop = require "shop"`
                    let local = &mut self.locals[index];
                    self.flow.settle(local);
                    if local.value.starts_with('@') && local.value.ends_with('/') {
                        reference.qualifier = Some(
                            format!(
                                "{}({}{table}){}",
                                facts::LUA_LOCAL_PREFIX,
                                local.value,
                                reference.name
                            )
                            .into(),
                        );
                    }
                } else if receiver == *"self"
                    && let Some(entries) = self.fields.get(reference.name.as_str())
                    && !self.functions.contains(reference.name.as_str())
                {
                    // `self.action()` behind `self.action = actions[name]`
                    reference.qualifier =
                        Some(format!("{}{entries}", facts::LUA_LOCAL_PREFIX).into());
                } else if let Some(spec) = required(receiver.as_str())
                    && self.active.get("require").copied().flatten().is_none()
                {
                    // `require "rows".open()`
                    reference.qualifier = Some(
                        format!("{}@{spec}/{}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                    );
                } else if let Some(made) = made_by(receiver.as_str()) {
                    let (owner, member) = made.split_once('.').unwrap_or((made, ""));
                    let value = match self.active.get(owner) {
                        Some(&Some(index)) => {
                            let local = &mut self.locals[index];
                            self.flow.settle(local);
                            match local.value.as_str() {
                                spec if spec.starts_with('@') && spec.ends_with('/') => {
                                    format!("{spec}{member}")
                                }
                                "" if local.parameter || local.previous.is_some() => continue,
                                _ => made.to_owned(),
                            }
                        }
                        _ => made.to_owned(),
                    };
                    // `new_row():open()` with `local function new_row()`
                    let function = match self.active.get(owner) {
                        Some(&Some(index)) if member.is_empty() => self.locals[index].value,
                        _ => Name::default(),
                    };
                    let function = if function.is_empty() {
                        value.as_str()
                    } else {
                        function.as_str()
                    };
                    let object =
                        object_of(&self.results, function).unwrap_or_else(|| format!("({value})"));
                    let object = if receiver.contains(':') {
                        kept(&object)
                    } else {
                        object
                    };
                    reference.qualifier = Some(
                        format!("{}{object}{}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                    );
                }
                continue;
            }
            let Some(&Some(index)) = self.active.get(reference.name.as_str()) else {
                // The global function of Lua 5.1, which 5.2 moved to `table`.
                if reference.name == *"unpack" && !self.unpacks {
                    reference.qualifier = Some(Name::from(facts::LUA_LOCAL_PREFIX));
                }
                continue;
            };
            let local = &mut self.locals[index];
            self.flow.settle(local);
            if self.closures.last().is_some_and(|open| index < open.locals) {
                local.captures.push(Capture::Use(position));
            }
            reference.qualifier = Some(if local.value.is_empty() {
                match local.argument {
                    Some(place) => format!("{}@%{place}/", facts::LUA_LOCAL_PREFIX).into(),
                    None => Name::from(facts::LUA_LOCAL_PREFIX),
                }
            } else {
                format!("{}{}", facts::LUA_LOCAL_PREFIX, local.value).into()
            });
        }
    }

    fn leave(&mut self, start: usize) {
        for mut local in self.locals.drain(start..).rev() {
            if !local.captures.is_empty() {
                self.flow.settle(&mut local);
            }
            self.active.insert(local.name, local.previous);
            if !local.methods.is_empty() {
                let mut names: Vec<&str> = local
                    .methods
                    .iter()
                    .map(|&position| self.refs[position].name.as_str())
                    .collect();
                names.sort_unstable();
                names.dedup();
                names.truncate(METHODS);
                let called: Name =
                    format!("{}&{}", facts::LUA_LOCAL_PREFIX, names.join(",")).into();
                for position in local.methods {
                    self.refs[position].qualifier = Some(called);
                }
            }
            // Closures capture the variable, not a snapshot. Walk its history
            // once backwards, so only later writes can affect a captured use.
            let mut future = String::new();
            for event in local.captures.into_iter().rev() {
                match event {
                    Capture::Write(value) => merge_choices(&mut future, &value),
                    Capture::Use(position) if !future.is_empty() => {
                        let reference = &mut self.refs[position];
                        let mut choices = future.clone();
                        if let Some(value) = reference
                            .qualifier
                            .and_then(|q| q.as_str().strip_prefix(facts::LUA_LOCAL_PREFIX))
                        {
                            merge_choices(&mut choices, value);
                        }
                        reference.qualifier =
                            Some(format!("{}{choices}", facts::LUA_LOCAL_PREFIX).into());
                    }
                    Capture::Use(_) => {}
                }
            }
        }
    }

    fn identifier(&self, node: tree_sitter::Node) -> Option<&'a str> {
        (node.kind() == "identifier")
            .then(|| node.utf8_text(self.source).ok())
            .flatten()
    }

    fn names(&mut self, names: tree_sitter::Node, start: usize) {
        self.advance(start);
        let names: smallvec::SmallVec<[&'a str; 4]> = names
            .named_children(&mut names.walk())
            .filter_map(|node| self.identifier(node))
            .collect();
        self.parameters(&names);
    }

    /// Parameters or the names of a loop.
    fn parameters(&mut self, names: &[&'a str]) {
        let end = self.end;
        // `return function(shop) .. end` gets what `require "it"(shop)` hands over.
        let module = match self.closures.as_mut_slice() {
            [open] => {
                !std::mem::replace(&mut open.taken, true)
                    && open.name.is_empty()
                    && end.is_some_and(|end| open.start >= end)
            }
            _ => false,
        };
        for (place, name) in names.iter().enumerate() {
            self.parameter(name);
            if let Some(local) = self.locals.last_mut().filter(|_| module) {
                local.argument = Some(place);
            }
        }
    }

    fn parameter(&mut self, name: &'a str) {
        self.local(name, Name::default());
        if let Some(local) = self.locals.last_mut() {
            local.parameter = true;
        }
    }

    fn function(&mut self, node: tree_sitter::Node) {
        let Some(id) = node.child_by_field_name("name") else {
            return;
        };
        let target = match self.identifier(id) {
            Some(name) => Target::Name(name),
            None => {
                let field = id
                    .child_by_field_name("field")
                    .or_else(|| id.child_by_field_name("method"))
                    .and_then(|field| self.identifier(field));
                Target::Member(self.table(id), field.unwrap_or_default())
            }
        };
        let local = node.child(0).is_some_and(|child| child.kind() == "local");
        self.declared(node.start_byte(), id.end_byte(), local, target);
    }

    /// `table` of `table.field` when it is a plain name.
    fn table(&self, node: tree_sitter::Node) -> Option<&'a str> {
        node.child_by_field_name("table")
            .and_then(|table| self.identifier(table))
    }

    fn declared(&mut self, start: usize, name_end: usize, local: bool, target: Target<'a>) {
        // The assembler and the cursor both visit declarations in byte order.
        while self
            .spans
            .get(self.symbol)
            .is_some_and(|&(first, _)| first < start)
        {
            self.symbol += 1;
        }
        let matched = self
            .spans
            .get(self.symbol)
            .is_some_and(|&(first, _)| first == start);
        self.declaring = match target {
            Target::Name(name) if local || matches!(self.active.get(name), Some(Some(_))) => {
                if matched {
                    format!("#{}", self.symbol).into()
                } else {
                    Name::default()
                }
            }
            Target::Name(name) => name.into(),
            Target::Member(Some(table), field) => format!("{table}.{field}").into(),
            _ => Name::default(),
        };
        match target {
            Target::Name(name) => {
                self.advance(name_end);
                let value = if matched {
                    Name::from(format!("#{}", self.symbol))
                } else {
                    Name::default()
                };
                if local {
                    self.local(name, value);
                } else if let Some(&Some(index)) = self.active.get(name) {
                    self.write(index, value);
                }
            }
            Target::Member(Some(table), _)
                if matched && self.returned.is_some_and(|returned| returned != table) =>
            {
                if let Some(symbol) = self.symbols.get_mut(self.symbol) {
                    symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
                }
            }
            _ => {}
        }
    }

    /// The function that the assignment starting here gives to a name: `open = function(a)`.
    fn assigned(&mut self, start: usize, name: &str) -> Option<Name> {
        let index = self.spans.partition_point(|&(first, _)| first < start);
        if self.spans.get(index)?.0 != start {
            return None;
        }
        let known = matches!(self.active.get(name), Some(Some(_)));
        let symbol = self
            .symbols
            .get_mut(index)
            .filter(|symbol| symbol.kind() == facts::SymKind::Fn && *symbol.name == *name)?;
        // The new value of a local is no global function.
        if known {
            symbol.exported = false;
        }
        Some(Name::from(format!("#{index}")))
    }

    /// The constant whose declaration starts here, in the form that names a local function.
    fn constant(&self, start: usize, name: &str) -> Option<Name> {
        let index = self.spans.partition_point(|&(first, _)| first < start);
        let symbol = self.symbols.get(index)?;
        if self.spans.get(index)?.0 != start || symbol.kind() != facts::SymKind::Const {
            return None;
        }
        // The further names of `local LOW, HIGH = 1, 9` stand behind all other symbols.
        let further = self.spans.len()..self.symbols.len();
        std::iter::once(index)
            .chain(further)
            .find(|&index| {
                let other = &self.symbols[index];
                *other.name == *name && other.end_line == symbol.end_line
            })
            .map(|index| Name::from(format!("#{index}")))
    }

    fn assignment(&mut self, node: tree_sitter::Node, local: bool) {
        let assignment = if local {
            parts(node).first().copied()
        } else {
            Some(node)
        };
        let mut pairs = smallvec::SmallVec::<[(Target, Given); 1]>::new();
        let mut tables = smallvec::SmallVec::new();
        if let Some(assignment) = assignment {
            let inner = parts(assignment);
            // `local a, b` has no values and is the list of its names.
            let (names, values) = if assignment.kind() == "variable_list" {
                (inner, NodeList::new())
            } else if let [names, values, ..] = inner.as_slice() {
                (parts(*names), parts(*values))
            } else {
                (NodeList::new(), NodeList::new())
            };
            if let Some(&call) = values.last().filter(|last| last.kind() == "function_call") {
                tables = self.handed(call);
            }
            let names = names.iter().filter(|name| name.kind() != "attribute");
            for (index, &name) in names.enumerate() {
                let given = given_at(
                    |index| values.get(index).map(|&value| self.given(value)),
                    index,
                );
                pairs.push((self.target(name), given));
            }
        }
        self.assign(node.start_byte(), node.end_byte(), local, &pairs, &tables);
    }

    fn target(&self, node: tree_sitter::Node) -> Target<'a> {
        if let Some(name) = self.identifier(node) {
            return Target::Name(name);
        }
        let field = node
            .child_by_field_name("field")
            .and_then(|field| self.identifier(field));
        match field {
            Some(field) if node.kind() == "dot_index_expression" => {
                Target::Member(self.table(node), field)
            }
            _ => Target::Other,
        }
    }

    fn assign(
        &mut self,
        start: usize,
        end: usize,
        local: bool,
        pairs: &[(Target<'a>, Given<'a>)],
        tables: &[&'a str],
    ) {
        self.advance(end);
        self.note_made(pairs, tables);
        let mut pending = smallvec::SmallVec::<[(&str, Name); 4]>::new();
        for &(target, given) in pairs {
            let function = matches!(given, Given::Function);
            let name = match target {
                Target::Name(name) => name,
                Target::Member(Some(table), field) => {
                    self.assign_member(start, table, field, given);
                    continue;
                }
                _ => continue,
            };
            if !local && !matches!(self.active.get(name), Some(Some(_))) {
                // `d = Date()` or `T = require "pl.tablex"` of a script: the file reads its global
                // like a local.
                let made = self.value(given);
                if made.starts_with(['(', '@']) {
                    pending.push((name, made));
                }
                continue;
            }
            let constant = (local && self.closures.is_empty())
                .then(|| self.constant(start, name))
                .flatten();
            let alias = constant
                .or_else(|| {
                    let assigned = function.then(|| self.assigned(start, name));
                    assigned.flatten()
                })
                .unwrap_or_else(|| self.value(given));
            pending.push((name, alias));
        }
        for (name, value) in pending {
            if local {
                self.local(name, value);
            } else if let Some(&Some(index)) = self.active.get(name) {
                self.write(index, value);
            } else {
                self.local(name, value);
            }
        }
        // `M.new = function() return setmetatable({}, Row) end`
        if let (&[(target, Given::Function)], Some((at, gives))) = (pairs, self.finished.take())
            && at == end
        {
            let function = match target {
                Target::Name(name) => self.value(Given::Name(name)),
                Target::Member(Some(table), field) => format!("{table}.{field}").into(),
                _ => Name::default(),
            };
            if !function.is_empty() && !function.contains(facts::LUA_LOCAL_SEPARATOR) {
                self.note_result(function, gives);
            }
        }
    }

    /// `Row = class(Base)` and `shop.Row = class(Base)` outside of functions, or for a table whose
    /// functions the file declares.
    fn note_made(&mut self, pairs: &[(Target<'a>, Given<'a>)], tables: &[&'a str]) {
        let call = self.call.take();
        let &[(Target::Name(name) | Target::Member(_, name), given)] = pairs else {
            return;
        };
        let made = matches!(
            given,
            Given::Made(_)
                | Given::MadeMember(..)
                | Given::MadeLoaded(..)
                | Given::Object(_)
                | Given::ObjectOf(_)
        );
        if made && (self.closures.is_empty() || self.tables.contains(name)) {
            let value = self.value(given);
            if value.starts_with('(') {
                self.note_table(name, &value, tables, call);
            }
        }
    }

    /// `Other.open = function` beside `return M`, and `M.open = open`, which gives a function to
    /// others.
    fn assign_member(&mut self, start: usize, table: &str, field: &'a str, given: Given<'a>) {
        // `Map.keys = tablex.keys`
        let value = self.value(given);
        if value.contains('[') {
            entries_in(&value, self.fields.entry(field).or_default());
        }
        // `made.show = show` in the function that makes the table, under no condition.
        let always = self.flow.path.len() == self.closures.len();
        let function = !matches!(given, Given::Function)
            && (always && value.starts_with('#')
                || self.flow.path.is_empty()
                    && (value.starts_with('@') && !value.ends_with('/')
                        || value.contains('.')
                            && !value.contains(['(', '@', '[', facts::LUA_LOCAL_SEPARATOR])));
        let shared = u8::from(self.returned == Some(table));
        let value = if function { value.as_str() } else { "?" };
        self.members
            .push((format!("{shared}\t{table}\t{field}"), value.to_owned()));
        let Some(returned) = self.returned else {
            return;
        };
        if returned != table {
            let index = self.spans.partition_point(|&(first, _)| first < start);
            if matches!(given, Given::Function)
                && self.spans.get(index).is_some_and(|span| span.0 == start)
                && let Some(symbol) = self.symbols.get_mut(index)
            {
                symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
            }
            return;
        }
        if self.flow.path.is_empty()
            && let Given::Name(value) = given
            && field == value
            && let Some(&Some(index)) = self.active.get(value)
            && let Some(symbol) = self
                .read(index)
                .strip_prefix('#')
                .and_then(|index| index.parse::<usize>().ok())
            && let Some(definition) = self.symbols.get_mut(symbol)
            && definition.name.as_str() == field
        {
            definition.exported = true;
        }
    }

    /// The text that `require "rows"` loads; `require` can be another function by now.
    fn loads(&mut self, spec: &str) -> bool {
        let known = self.active.get("require").copied().flatten();
        !spec.contains(['\u{1e}', '\u{1f}'])
            && known
                .is_none_or(|index| matches!(self.read(index).as_str(), "require" | "_G.require"))
    }

    /// The value in a form that needs no tree.
    fn given(&self, node: tree_sitter::Node) -> Given<'a> {
        let callee = match node.kind() {
            "function_definition" => return Given::Function,
            "function_call" => node.child_by_field_name("name"),
            "bracket_index_expression" => return self.entry(node),
            "binary_expression" => return self.either(node),
            _ => return self.plain(node),
        };
        if let Some(callee) = callee {
            // `row:open()` and `Row(1)(2)`
            if callee.kind() == "function_call" {
                return call_of(self.given(callee));
            }
            if callee.kind() == "method_index_expression" {
                let object = callee.child_by_field_name("table");
                let method = callee
                    .child_by_field_name("method")
                    .and_then(|method| self.identifier(method));
                return match (object, method) {
                    (Some(object), Some(method)) => method_of(self.given(object), method),
                    _ => Given::Other,
                };
            }
        }
        match callee.map(|callee| (callee.kind(), self.plain(callee))) {
            Some(("identifier", Given::Name(name))) => match self.plain(node) {
                Given::Loaded(spec) => Given::Loaded(spec),
                _ if name == "require" => self.beside(node).unwrap_or(Given::Made(name)),
                _ => self
                    .tried(node, name)
                    .map(Given::Tried)
                    .or_else(|| self.object(node, name))
                    .unwrap_or(Given::Made(name)),
            },
            Some(("dot_index_expression", Given::Member(table, field))) => {
                Given::MadeMember(table, field)
            }
            Some(("dot_index_expression", Given::LoadedMember(spec, field))) => {
                Given::MadeLoaded(spec, field)
            }
            _ => Given::Other,
        }
    }

    /// `name`, `require "rows"` and a member of either.
    fn plain(&self, node: tree_sitter::Node) -> Given<'a> {
        if let Some(name) = self.identifier(node) {
            return Given::Name(name);
        }
        if let Some(spec) = self.spec(node) {
            return Given::Loaded(spec);
        }
        if node.kind() != "dot_index_expression" {
            return Given::Other;
        }
        let field = node
            .child_by_field_name("field")
            .and_then(|field| self.identifier(field));
        let (Some(table), Some(field)) = (node.child_by_field_name("table"), field) else {
            return Given::Other;
        };
        match (self.identifier(table), self.spec(table)) {
            (Some(name), _) => Given::Member(name, field),
            (None, Some(spec)) => Given::LoadedMember(spec, field),
            _ => Given::Other,
        }
    }

    fn beside(&self, call: tree_sitter::Node) -> Option<Given<'a>> {
        let source = std::str::from_utf8(self.source).ok()?;
        let arguments = call.child_by_field_name("arguments")?;
        beside(source, source.get(arguments.byte_range())?).map(Given::Beside)
    }

    /// `rows` of `pcall(require, "rows")`
    fn tried(&self, call: tree_sitter::Node, name: &str) -> Option<&'a str> {
        let arguments = parts(call.child_by_field_name("arguments")?);
        let [loader, spec] = arguments.as_slice() else {
            return None;
        };
        if name != "pcall" || self.identifier(*loader)? != "require" {
            return None;
        }
        spec.child_by_field_name("content")?
            .utf8_text(self.source)
            .ok()
    }

    /// `Row` of `setmetatable({}, Row)` and `setmetatable({}, { __index = Row })`
    fn object(&self, call: tree_sitter::Node, name: &str) -> Option<Given<'a>> {
        let arguments = parts(call.child_by_field_name("arguments")?);
        let [_, class] = arguments.as_slice() else {
            return None;
        };
        if name != "setmetatable" {
            return None;
        }
        if let Some(spec) = self.spec(*class) {
            return Some(Given::ObjectOf(spec));
        }
        if class.kind() != "table_constructor" {
            return self.identifier(*class).map(Given::Object);
        }
        let indexed = parts(*class).into_iter().rev().find(|field| {
            field
                .child_by_field_name("name")
                .is_some_and(|name| self.identifier(name) == Some("__index"))
        })?;
        self.identifier(indexed.child_by_field_name("value")?)
            .map(Given::Object)
    }

    /// `rows[key]`, unless the key is written there.
    fn entry(&self, node: tree_sitter::Node) -> Given<'a> {
        let stated = node.child_by_field_name("field").is_none_or(|key| {
            matches!(
                key.kind(),
                "number" | "string" | "true" | "false" | "unary_expression"
            )
        });
        node.child_by_field_name("table")
            .filter(|_| !stated)
            .and_then(|table| self.identifier(table))
            .map_or(Given::Other, Given::Entry)
    }

    /// `first or second` with a single operator
    fn either(&self, node: tree_sitter::Node) -> Given<'a> {
        let side = |name: &str| {
            node.child_by_field_name(name)
                .filter(|side| !matches!(side.kind(), "binary_expression" | "unary_expression"))
        };
        let or = node
            .child_by_field_name("operator")
            .is_some_and(|sign| sign.kind() == "or");
        match (side("left"), side("right")) {
            (Some(left), Some(right)) if or => either(self.given(left), self.given(right)),
            _ => Given::Other,
        }
    }

    fn spec(&self, call: tree_sitter::Node) -> Option<&'a str> {
        if call.kind() != "function_call"
            || self.identifier(call.child_by_field_name("name")?)? != "require"
        {
            return None;
        }
        call.child_by_field_name("arguments")?
            .named_child(0)?
            .child_by_field_name("content")?
            .utf8_text(self.source)
            .ok()
    }

    fn value(&mut self, given: Given<'a>) -> Name {
        match given {
            Given::Name(name) => self
                .active
                .get(name)
                .copied()
                .flatten()
                .map_or_else(|| Name::from(name), |index| self.read(index)),
            Given::Loaded(spec) if self.loads(spec) => format!("@{spec}/").into(),
            Given::Loaded(_) => self.made(Given::Name("require")),
            Given::Called(spec) if self.loads(spec) => format!("@{spec}()/").into(),
            Given::Beside(module) if self.loads(module) => format!("@~{module}/").into(),
            Given::LoadedMember(spec, field) if self.loads(spec) => {
                format!("@{spec}/{field}").into()
            }
            Given::Member(owner, field) => {
                if let Some(&Some(index)) = self.active.get(owner) {
                    if self.locals[index].parameter
                        || self.locals[index].previous.is_some() && self.read(index).is_empty()
                    {
                        return Name::default();
                    }
                    let alias = self.read(index).as_str();
                    if alias.starts_with('@') && alias.ends_with('/') {
                        return format!("{alias}{field}").into();
                    }
                    // `if not ok then rows = require "other" end`
                    let mut choices = String::new();
                    for module in alias.split(facts::LUA_LOCAL_SEPARATOR) {
                        if module.starts_with('@') && module.ends_with('/') {
                            merge_choices(&mut choices, &format!("{module}{field}"));
                        }
                    }
                    if !choices.is_empty() {
                        return choices.into();
                    }
                }
                format!("{owner}.{field}").into()
            }
            Given::Made(name) => self.made(Given::Name(name)),
            Given::MadeMember(owner, field) => self.made(Given::Member(owner, field)),
            Given::MadeLoaded(spec, field) => self.made(Given::LoadedMember(spec, field)),
            Given::Object(table) => {
                let class = self.value(Given::Name(table));
                if class.starts_with('@') && class.ends_with('/') {
                    format!("({class})").into()
                } else {
                    format!("(={table})").into()
                }
            }
            Given::ObjectOf(spec) if self.loads(spec) => format!("(@{spec}/)").into(),
            Given::Kept(name, method) => {
                let object = self.value(Given::Name(name));
                if object.starts_with('(') {
                    return kept(&object).into();
                }
                let entries = self.entries.get(method);
                entries.map(Name::from).unwrap_or_default()
            }
            Given::Chain(name) => kept(&self.made(Given::Name(name))).into(),
            Given::ChainMember(owner, field) => {
                kept(&self.made(Given::Member(owner, field))).into()
            }
            Given::ChainLoaded(spec, field) => {
                kept(&self.made(Given::LoadedMember(spec, field))).into()
            }
            Given::Entry(table) => self.entry_of(table),
            Given::Entries(first, second) => {
                let mut choices = String::new();
                for table in [first, second] {
                    let entry = self.entry_of(table);
                    if !entry.is_empty() {
                        merge_choices(&mut choices, &entry);
                    }
                }
                choices.into()
            }
            Given::Default(spec) if self.loads(spec) => {
                format!("{}@{spec}/", facts::LUA_LOCAL_SEPARATOR).into()
            }
            Given::LoadedMember(..)
            | Given::ObjectOf(_)
            | Given::Default(_)
            | Given::Called(_)
            | Given::Beside(_)
            | Given::Tried(_)
            | Given::Indexed(_)
            | Given::Function
            | Given::Other => Name::default(),
        }
    }

    /// `Date(2024)`, `xml.new("a")`: an object of whatever that makes.
    fn made(&mut self, callee: Given<'a>) -> Name {
        let made = self.value(callee);
        if let Given::Name(name) = callee
            && made.starts_with('(')
        {
            // `Row(1)` behind `Row = class(Base)`
            return format!("({name})").into();
        }
        if let Some(entries) = self.entries.get(made.as_str()) {
            return entries.into();
        }
        let plain = !made.is_empty() && !made.contains(['(', facts::LUA_LOCAL_SEPARATOR]);
        if plain {
            object_of(&self.results, &made)
                .unwrap_or_else(|| format!("({made})"))
                .into()
        } else {
            Name::default()
        }
    }

    /// `[rows]` for an entry of a table of this file.
    fn entry_of(&mut self, table: &'a str) -> Name {
        let value = self.value(Given::Name(table));
        let parameter = match self.active.get(table) {
            Some(&Some(index)) => self.locals[index].parameter,
            _ => false,
        };
        let known = value.is_empty() || value == *table || value.starts_with(['(', '#']);
        if known && !parameter {
            format!("[{table}]").into()
        } else {
            Name::default()
        }
    }

    fn local(&mut self, name: &'a str, value: Name) {
        let previous = self.active.insert(name, Some(self.locals.len())).flatten();
        self.locals.push(Local {
            name,
            previous,
            value,
            captures: Vec::new(),
            parameter: false,
            argument: None,
            methods: Vec::new(),
            depth: self.flow.path.len(),
            pending: Vec::new(),
        });
    }

    fn read(&mut self, index: usize) -> Name {
        let local = &mut self.locals[index];
        self.flow.settle(local);
        local.value
    }

    fn write(&mut self, index: usize, value: Name) {
        let local = &mut self.locals[index];
        self.flow.settle(local);
        if self.flow.path.len() > local.depth
            && let Some(&id) = self.flow.path.last()
        {
            local.mark(id, self.flow.branches[id].splits.len() + 1, local.value);
        } else if !local.captures.is_empty() {
            local.captures.push(Capture::Write(value));
        }
        local.value = value;
    }
}

type NodeList<'tree> = smallvec::SmallVec<[tree_sitter::Node<'tree>; 4]>;

/// The named children without comments.
fn parts(node: tree_sitter::Node<'_>) -> NodeList<'_> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// `Row` of `function Row:open(a)`, `Row.open = function(a)` and `shop.Row.open = function(a)`.
fn table_of<'s>(signature: &'s str, name: &str) -> Option<&'s str> {
    let head = signature.trim_start();
    let path = match head.strip_prefix("function ") {
        Some(rest) => rest.split('(').next()?,
        None => head.split_once(" = function")?.0,
    };
    let table = path.trim().strip_suffix(name)?.strip_suffix(['.', ':'])?;
    table.rsplit('.').next().filter(|table| !table.is_empty())
}

/// `(rows.new~)`: what a method of the object `(rows.new)` gives back.
fn kept(object: &str) -> String {
    match object.strip_prefix('(').and_then(|it| it.strip_suffix(')')) {
        Some(made) => format!("({}~)", made.trim_end_matches('~')),
        None => String::new(),
    }
}

/// Adds the entries of tables, `[rows]`, among the choices of a value.
fn entries_in(value: &str, entries: &mut String) {
    for one in value.split(facts::LUA_LOCAL_SEPARATOR) {
        if one.starts_with('[') {
            merge_choices(entries, one);
        }
    }
}

/// `(#3=Row)`: the object that a function of the file gives back, when it says which.
fn object_of(results: &crate::domain::hash::FastMap<Name, Name>, function: &str) -> Option<String> {
    let object = results.get(function).filter(|object| !object.is_empty())?;
    Some(match object.strip_prefix("(=") {
        Some(class) => format!("({function}={class}"),
        None => object.to_string(),
    })
}

/// `rows` of the receiver `require "rows"` or `require("rows")`.
fn required(receiver: &str) -> Option<&str> {
    let text = receiver.strip_prefix("require")?.trim();
    let text = match text.strip_prefix('(') {
        Some(inside) => inside.strip_suffix(')')?.trim(),
        None => text,
    };
    let quote = text.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
    let spec = text.strip_prefix(quote)?.strip_suffix(quote)?;
    let plain = !spec.is_empty() && !spec.contains(['"', '\'', '\u{1e}', '\u{1f}']);
    plain.then_some(spec)
}

/// The member of every module and object that a conditional value can be.
fn member_of_each(value: &str, member: &str) -> Option<String> {
    let mut choices = String::new();
    for one in value
        .strip_prefix(facts::LUA_LOCAL_SEPARATOR)?
        .split(facts::LUA_LOCAL_SEPARATOR)
    {
        if one.starts_with('(') || one.starts_with('@') && one.ends_with('/') {
            merge_choices(&mut choices, &format!("{one}{member}"));
        }
    }
    (!choices.is_empty()).then_some(choices)
}

/// `xml.new` of `xml.new 'top' : addtag 'child'` and `Date` of `Date(2024):next()`: the first call
/// of a chain, whose methods give back the object as a rule.
fn made_by(receiver: &str) -> Option<&str> {
    let end = receiver.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))?;
    let (made, rest) = receiver.split_at(end);
    let called = rest.trim_start().starts_with(['(', '\'', '"', '{']);
    let plain = !made.is_empty()
        && made.matches('.').count() < 2
        && !made.starts_with(|ch: char| ch.is_ascii_digit() || ch == '.');
    (called && plain).then_some(made)
}

// Keep inferred choices distinct and bounded even for repeated self-assignments.
// The leading separator signals that a unique residual is still conditional.
fn merge_choices(choices: &mut String, value: &str) {
    for alternative in value.split(facts::LUA_LOCAL_SEPARATOR) {
        if choices.is_empty() {
            choices.push(facts::LUA_LOCAL_SEPARATOR);
        }
        if alternative.is_empty()
            || choices
                .split(facts::LUA_LOCAL_SEPARATOR)
                .any(|s| s == alternative)
        {
            continue;
        }
        if choices.len() + alternative.len() > facts::QUALIFIER_TEXT_BUDGET {
            break;
        }
        if choices.len() > 1 {
            choices.push(facts::LUA_LOCAL_SEPARATOR);
        }
        choices.push_str(alternative);
    }
}

/// Files listed in a `.toc` addon manifest (one path per line, `#` comments and `##` metadata
/// skipped), as imports relative to the manifest.
pub fn toc_imports(text: &str, facts: &mut Facts) {
    for (index, line) in text.lines().enumerate() {
        let path = line.trim();
        if path.is_empty() || path.starts_with('#') {
            continue;
        }
        facts.imports.push(Import {
            spec: path.replace('\\', "/").into(),
            line: index as u32 + 1,
            ..Import::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_lists_files_without_metadata() {
        let mut facts = Facts::default();
        toc_imports(
            "## Interface: 110000\n## Title: Store\n\n# core\nLibs\\LibStub\\LibStub.lua\nCore.lua\nUI.xml\n",
            &mut facts,
        );
        let specs: Vec<(u32, &str)> = facts
            .imports
            .iter()
            .map(|import| (import.line, import.spec.as_str()))
            .collect();
        assert_eq!(
            specs,
            [
                (5, "Libs/LibStub/LibStub.lua"),
                (6, "Core.lua"),
                (7, "UI.xml")
            ]
        );
    }
}
